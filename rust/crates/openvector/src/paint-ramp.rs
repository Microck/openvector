//! Recover the spatial coordinate of a ramp before estimating its colors.
//! A shaded paint can double back through the same colors on both sides
//! of a highlight. Sorting the observed RGB values loses this distinction.
use super::{
    Axis, Gradient, Shade, contour,
    illumination::{BEND, COEFFICIENTS, components, position, take_component},
    spectrum::{Color, STEP, color, dot, project, sub},
    tones::{adjacent, bgra, canvas, distance, neighbors},
};
use crate::{fitting::solve_normal_equations, image_resize::OwnedImage, region_gradient::spatial_fold};
use std::array::from_fn;
use std::sync::atomic::{AtomicBool, Ordering};
type Point = [f64; 2];

#[derive(Clone, Copy, Debug)]
enum Frame {
    Line(Point),
    // Distance from the center after the shear [a b; 0 1].
    // Overall scale is arbitrary since the stops move with it.
    Oval([f64; 4]),
}
impl Frame {
    fn coordinate(self, [x, y]: Point) -> (f64, [f64; 4]) {
        match self {
            Self::Line([c, s]) => (x * c + y * s, [-x * s + y * c, 0., 0., 0.]),
            Self::Oval([u, v, a, b]) => {
                let (x, y) = (x - u, y - v);
                let p = a * x + b * y;
                let r = (p * p + y * y).sqrt();
                let t = if r > 0. { p / r } else { 0. };
                (r, [-a * t, -b * t - if r > 0. { y / r } else { 0. }, x * t, y * t])
            }
        }
    }
    // Maximum change in the ramp coordinate across half a sample cell.
    fn radius(self) -> f64 {
        match self {
            Self::Line([c, s]) => (c.abs() + s.abs()) / 2.,
            Self::Oval([_, _, a, b]) => libm::hypot(a.abs() + b.abs(), 1.) / 2.,
        }
    }
    fn axis(self, lo: f64, hi: f64) -> (f64, Axis) {
        match self {
            Self::Line([a, b]) => (lo, Axis::Linear([[lo * a, lo * b], [hi * a, hi * b]])),
            Self::Oval([x, y, a, b]) => (0., Axis::Radial([hi / a, 0., -b * hi / a, hi, x, y])),
        }
    }
    fn advance(self, step: [f64; 4], damping: f64) -> Self {
        match self {
            Self::Line([c, s]) => {
                let t = step[0] * damping;
                let len = libm::hypot(1., t);
                Self::Line([(c - t * s) / len, (s + t * c) / len])
            }
            Self::Oval(q) => Self::Oval(from_fn(|i| q[i] + damping * step[i])),
        }
    }
}

// A discontinuity can dominate the covariance of two flat colors. Use
// the same second-difference bound as local illumination to measure an
// axis. The finished profile must still explain every exposed pixel.
fn derivatives(im: &OwnedImage, train: &[bool]) -> impl Iterator<Item = (usize, [Point; 3], bool)> {
    let w = im.width;
    train.iter().enumerate().filter_map(move |(i, &sample)| {
        if !sample {
            return None;
        }
        let [l, r, t, b] = neighbors(i, w, train.len());
        if [l, r, t, b].iter().any(|&j| j == i || !train[j]) {
            return None;
        }
        let mut slopes = [[0.; 2]; 3];
        let mut smooth = true;
        for (k, slope) in slopes.iter_mut().enumerate() {
            let at = |j| f64::from(im.bgra[4 * j + k]);
            smooth &= (at(l) + at(r) - 2. * at(i)).abs() <= BEND && (at(t) + at(b) - 2. * at(i)).abs() <= BEND;
            *slope = [(at(r) - at(l)) / 2., (at(b) - at(t)) / 2.];
        }
        Some((i, slopes, smooth))
    })
}

// The channel derivatives are parallel to Qp+g, for a symmetric positive
// Q in radial paints. Normalize its trace to two and solve the linear
// equations (Qp+g) × gradient = 0. A constant normal gives a line.
fn frames(im: &OwnedImage, train: &[bool]) -> Vec<Frame> {
    let w = im.width;
    let mut gram = [[0.; 4]; 4];
    let mut rhs = [0.; 4];
    let mut count = 0.;
    let mid = [w as f64 / 2., im.height as f64 / 2.];
    for (i, slopes, smooth) in derivatives(im, train) {
        if !smooth || slopes == [[0.; 2]; 3] {
            continue;
        }
        let [u, v] = position(i, w);
        let (x, y) = (u - mid[0], v - mid[1]);
        for [dx, dy] in slopes {
            let row = [dy, -dx, x * dy + y * dx, y * dy - x * dx];
            for j in 0..4 {
                rhs[j] += row[j] * (y * dx - x * dy);
                for k in 0..4 {
                    gram[j][k] += row[j] * row[k]
                }
            }
            count += 1.;
        }
    }
    let mut models = Vec::new();
    if count < 3. * COEFFICIENTS as f64 || gram[0][0] + gram[1][1] <= count / 12. {
        return models;
    }
    let angle = libm::atan2(-2. * gram[0][1], gram[1][1] - gram[0][0]) / 2.;
    models.push(Frame::Line([libm::cos(angle), libm::sin(angle)]));
    let mut axis = [rhs[0], rhs[1]];
    let mut circle = from_fn(|i| from_fn(|j| gram[i][j]));
    solve_normal_equations(&mut circle, &mut axis);
    let add = |out: &mut Vec<Frame>, q: [f64; 4]| {
        if q.into_iter().all(f64::is_finite) && q[2] > 0. {
            out.push(Frame::Oval(q))
        }
    };
    add(&mut models, [mid[0] - axis[0], mid[1] - axis[1], 1., 0.]);
    solve_normal_equations(&mut gram, &mut rhs);
    let [u, v, d, b] = rhs;
    let det = 1. - d * d - b * b;
    if det > 0. {
        add(
            &mut models,
            [
                mid[0] - (u * (1. - d) - v * b) / det,
                mid[1] - (v * (1. + d) - u * b) / det,
                (1. + d) / det.sqrt(),
                b / det.sqrt(),
            ],
        );
    }
    models
}

#[derive(Clone, Copy)]
struct Sample {
    p: Point,
    c: Color,
}
#[derive(Clone)]
struct Profile {
    axis: Frame,
    knots: Vec<f64>,
    rgb: Vec<Color>,
    loss: f64,
}

fn interval(t: f64, k: &[f64]) -> (usize, f64) {
    let j = k.partition_point(|&v| v < t).clamp(1, k.len() - 1) - 1;
    (j, (t - k[j]) / (k[j + 1] - k[j]))
}
fn mix(a: Color, b: Color, t: f64) -> Color {
    from_fn(|i| a[i] + t * (b[i] - a[i]))
}

/// Sums over the samples between two stops. A sample at fraction u gives
/// v = 1 - u to the first stop and u to the second. The fit, its loss and
/// its next step are all polynomials in these sums, so a trial with other
/// colors or stops does not have to visit the samples again.
/// Colors are measured from a straight line between the ends. Close to the
/// fit only small numbers are summed, which keeps the loss as exact as a
/// sum over the samples.
#[derive(Clone, Default)]
struct Section {
    // Sums of v v, u v and u u.
    square: [f64; 3],
    // Error weighted by v and by u, then the squared error.
    error: [Color; 2],
    energy: f64,
    // Size of the terms added and removed since the samples were read.
    // An energy far below it is mostly rounding.
    scale: f64,
    // Derivative of the coordinate by the frame, weighted by v and by u,
    // by each channel, and by itself.
    slope: [[f64; 4]; 2],
    tint: [[f64; 4]; 3],
    gram: [[f64; 4]; 4],
}
impl Section {
    // Only the first N derivatives are in use.
    fn add<const N: usize>(&mut self, u: f64, e: Color, row: [f64; 4]) {
        let v = 1. - u;
        for (sum, x) in self.square.iter_mut().zip([v * v, u * v, u * u]) {
            *sum += x;
        }
        for k in 0..3 {
            self.error[0][k] += v * e[k];
            self.error[1][k] += u * e[k];
        }
        self.energy += dot(e, e);
        for i in 0..N {
            self.slope[0][i] += v * row[i];
            self.slope[1][i] += u * row[i];
            for k in 0..3 {
                self.tint[k][i] += e[k] * row[i];
            }
            for j in 0..N {
                self.gram[i][j] += row[i] * row[j];
            }
        }
    }

    // Add a part of this section. The part's own ends have weights p and q
    // on the first stop here. They lie between zero and one, so the sums
    // keep their precision.
    fn append(&mut self, part: &Self, p: f64, q: f64) {
        let (r, s) = (1. - p, 1. - q);
        let [vv, uv, uu] = part.square;
        self.square[0] += p * p * vv + 2. * p * q * uv + q * q * uu;
        self.square[1] += p * r * vv + (p * s + q * r) * uv + q * s * uu;
        self.square[2] += r * r * vv + 2. * r * s * uv + s * s * uu;
        for k in 0..3 {
            let [a, b] = [part.error[0][k], part.error[1][k]];
            self.error[0][k] += p * a + q * b;
            self.error[1][k] += r * a + s * b;
        }
        self.energy += part.energy;
        self.scale += part.scale;
        for i in 0..4 {
            let [a, b] = [part.slope[0][i], part.slope[1][i]];
            self.slope[0][i] += p * a + q * b;
            self.slope[1][i] += r * a + s * b;
            for k in 0..3 {
                self.tint[k][i] += part.tint[k][i];
            }
            for j in 0..4 {
                self.gram[i][j] += part.gram[i][j];
            }
        }
    }

    // Measure from a line that is lower by a at the first end and by b at
    // the second.
    fn lower(&mut self, a: Color, b: Color) {
        let [vv, uv, uu] = self.square;
        self.scale += self.energy.abs();
        for term in [
            2. * dot(a, self.error[0]),
            2. * dot(b, self.error[1]),
            dot(a, a) * vv,
            2. * dot(a, b) * uv,
            dot(b, b) * uu,
        ] {
            self.energy += term;
            self.scale += term.abs();
        }
        for k in 0..3 {
            self.error[0][k] += a[k] * vv + b[k] * uv;
            self.error[1][k] += a[k] * uv + b[k] * uu;
            for i in 0..4 {
                self.tint[k][i] += a[k] * self.slope[0][i] + b[k] * self.slope[1][i];
            }
        }
    }
}

// The line of each section joins the given colors of its two stops.
fn measure(samples: &[Sample], axis: Frame, knots: &[f64], rgb: &[Color]) -> Vec<Section> {
    fn scan<const N: usize>(samples: &[Sample], axis: Frame, knots: &[f64], rgb: &[Color]) -> Vec<Section> {
        let mut sections = vec![Section::default(); knots.len() - 1];
        let scale: Vec<_> = knots.windows(2).map(|k| 1. / (k[1] - k[0])).collect();
        // Neighboring samples have nearly the same coordinate. Walk from
        // the last interval instead of searching for each one.
        let mut j = 0;
        for s in samples {
            let (t, row) = axis.coordinate(s.p);
            while j + 1 < sections.len() && t > knots[j + 1] {
                j += 1;
            }
            while j > 0 && t <= knots[j] {
                j -= 1;
            }
            let u = (t - knots[j]) * scale[j];
            sections[j].add::<N>(u, sub(s.c, mix(rgb[j], rgb[j + 1], u)), row);
        }
        sections
    }
    match axis {
        Frame::Line(_) => scan::<1>(samples, axis, knots, rgb),
        Frame::Oval(_) => scan::<4>(samples, axis, knots, rgb),
    }
}

// Without a stop its two sections are one. The axis has not moved, so
// their sums still hold.
fn without(
    model: &Profile,
    sections: &[Section],
    k: usize,
    gather: impl Fn(Frame, &[f64], &[Color]) -> Vec<Section>,
) -> Option<(Profile, Vec<Section>)> {
    let (knots, rgb) = (&model.knots, &model.rgb);
    let share = (knots[k + 1] - knots[k]) / (knots[k + 1] - knots[k - 1]);
    let gap = sub(rgb[k], mix(rgb[k + 1], rgb[k - 1], share));
    let mut merged = Section::default();
    for (part, [a, b], [p, q]) in [(k - 1, [[0.; 3], gap], [1., share]), (k, [gap, [0.; 3]], [share, 0.])] {
        let mut part = sections[part].clone();
        part.lower(a, b);
        merged.append(&part, p, q);
    }
    let mut sections = sections.to_vec();
    sections.splice(k - 1..=k, [merged]);
    let (mut knots, mut rgb) = (knots.clone(), rgb.clone());
    knots.remove(k);
    rgb.remove(k);
    Profile::solve(model.axis, knots, rgb, sections, gather)
}

/// Samples in order along a fixed axis, with a section for each run of
/// them. Any interval is then a few whole runs and two partial ones.
struct Ordered {
    points: Vec<(f64, Color)>,
    runs: Vec<Section>,
}
impl Ordered {
    // This length only balances the partial runs against the whole ones.
    const RUN: usize = 256;

    fn new(samples: &[Sample], axis: Frame) -> Self {
        let mut points: Vec<_> = samples.iter().map(|s| (axis.coordinate(s.p).0, s.c)).collect();
        points.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let runs = points
            .chunks(Self::RUN)
            .map(|run| {
                let (a, b) = (run[0], run[run.len() - 1]);
                let mut section = Section::default();
                for &(t, c) in run {
                    let u = if a.0 < b.0 { (t - a.0) / (b.0 - a.0) } else { 0. };
                    section.add::<0>(u, sub(c, mix(a.1, b.1, u)), [0.; 4]);
                }
                section
            })
            .collect();
        Self { points, runs }
    }

    fn measure(&self, knots: &[f64], rgb: &[Color]) -> Vec<Section> {
        let mut start = 0;
        let mut sections = Vec::with_capacity(knots.len() - 1);
        for (j, k) in knots.windows(2).enumerate() {
            let (a, b) = (k[0], k[1]);
            let end = if j + 2 == knots.len() { self.points.len() } else { self.points.partition_point(|s| s.0 <= b) };
            let mut section = Section::default();
            while start < end {
                let stop = start + Self::RUN;
                if start.is_multiple_of(Self::RUN) && stop <= end {
                    let [(p, c), (q, d)] = [start, stop - 1].map(|i| {
                        let (t, c) = self.points[i];
                        let weight = (b - t) / (b - a);
                        (weight, sub(c, mix(rgb[j + 1], rgb[j], weight)))
                    });
                    let mut run = self.runs[start / Self::RUN].clone();
                    run.lower(c, d);
                    section.append(&run, p, q);
                    start = stop;
                } else {
                    let (t, c) = self.points[start];
                    let u = (t - a) / (b - a);
                    section.add::<0>(u, sub(c, mix(rgb[j], rgb[j + 1], u)), [0.; 4]);
                    start += 1;
                }
            }
            sections.push(section);
        }
        sections
    }
}

impl Profile {
    fn color(&self, t: f64) -> Color {
        let (j, u) = interval(t, &self.knots);
        mix(self.rgb[j], self.rgb[j + 1], u)
    }
    // A subpixel sliver contributes no training data. Its premultiplied
    // color must still be a mixture of the substrate and this ramp within
    // the cell. The greatest deviation occurs at an endpoint or a stop.
    fn explains(&self, t: f64, error: Color) -> bool {
        let d = dot(error, error).sqrt() - 3f64.sqrt() * BEND;
        if d <= 0. {
            return true;
        }
        let r = self.axis.radius();
        let c = self.color(t);
        [t - r, t + r].into_iter().chain(self.knots.iter().copied().filter(|v| (*v - t).abs() <= r)).any(|v| {
            let e = sub(c, self.color(v));
            dot(e, e) >= d * d
        })
    }

    fn export(&self, samples: &[Sample], lo: f64, hi: f64) -> Option<Gradient> {
        let last = self.knots.len() - 1;
        let mut stops = Vec::with_capacity(last + 1);
        for (i, &k) in self.knots.iter().enumerate() {
            let mut t = if i == 0 {
                lo
            } else if i == last {
                hi
            } else {
                k
            };
            let c = self.color(t);
            let ink = bgra(c, 1.);
            // Stop colors are bytes. Move each endpoint by the component
            // of the rounding error along its slope. This preserves that
            // part of the ramp without displacing an interior knot.
            if i == 0 || i == last {
                let j = if i == 0 { 0 } else { last - 1 };
                let d = sub(self.rgb[j + 1], self.rgb[j]);
                let e = sub(color(&ink), c);
                let span = self.knots[j + 1] - self.knots[j];
                t += span * dot(e, d) / dot(d, d).max(f64::EPSILON);
                if matches!(self.axis, Frame::Oval(_)) {
                    t = t.max(0.)
                }
            }
            stops.push((t, ink));
        }
        let end = stops[last].0;
        if stops.windows(2).any(|s| s[0].0 >= s[1].0) || !self.evidenced(samples, lo.min(stops[0].0), hi.max(end)) {
            return None;
        }
        let (start, axis) = self.axis.axis(stops[0].0, end);
        for (t, _) in &mut stops {
            *t = (*t - start) / (end - start);
        }
        Some(Gradient { axis, stops })
    }

    fn evidenced(&self, samples: &[Sample], lo: f64, hi: f64) -> bool {
        let mut knots = self.knots.clone();
        knots[0] = lo;
        *knots.last_mut().unwrap() = hi;
        self.resolved_slopes(samples, &knots).all(|ok| ok)
    }

    // A fitted stop locates the meeting of two slopes. Resolve each
    // independently, using only cells that do not straddle another slope.
    fn resolved_slopes(&self, samples: &[Sample], knots: &[f64]) -> impl Iterator<Item = bool> {
        let last = knots.len() - 1;
        let mut gram = vec![[0.; 3]; last];
        let r = self.axis.radius();
        for s in samples {
            let t = self.axis.coordinate(s.p).0;
            let (j, u) = interval(t, knots);
            if (j > 0 && t - r < knots[j]) || (j + 1 < last && t + r > knots[j + 1]) {
                continue;
            }
            let v = 1. - u;
            gram[j][0] += v * v;
            gram[j][1] += u * v;
            gram[j][2] += u * u;
        }
        // Diagonal entries of the inverse Gram matrix give the variance
        // at the exposed ends, in units of one observed pixel's variance.
        gram.into_iter().map(|[a, b, c]| a > 0. && c > 0. && a * c - b * b >= a.max(c))
    }

    // A crossing mark can hide a stop. A single continuous stretch of
    // measured slopes must still explain most of the held-out cells.
    fn measured_span(
        &self,
        samples: &[Sample],
        knots: &[f64],
        check: impl ExactSizeIterator<Item = (f64, f64)>,
    ) -> Option<std::ops::RangeInclusive<usize>> {
        let n = check.len();
        let last = knots.len() - 1;
        let mut votes = vec![0; last];
        for (t, tone) in check {
            if (knots[0]..=knots[last]).contains(&t) && (self.color(t)[0] - tone).abs() <= BEND {
                votes[interval(t, knots).0] += 1;
            }
        }
        let (mut first, mut count) = (0, 0);
        for (end, measured) in self.resolved_slopes(samples, knots).chain([false]).enumerate() {
            if measured {
                count += votes[end];
            } else if count * 2 > n {
                return Some(first..=end);
            } else {
                first = end + 1;
                count = 0;
            }
        }
        None
    }

    #[cfg(test)]
    fn estimate(samples: &[Sample], axis: Frame, knots: Vec<f64>) -> Option<Self> {
        let rgb = vec![[0.; 3]; knots.len()];
        Some(Self::trial(axis, knots, rgb, |axis, knots, rgb| measure(samples, axis, knots, rgb))?.0)
    }

    // Fit the colors of these stops, starting from a guess of them.
    fn trial(
        axis: Frame,
        knots: Vec<f64>,
        rgb: Vec<Color>,
        gather: impl Fn(Frame, &[f64], &[Color]) -> Vec<Section>,
    ) -> Option<(Self, Vec<Section>)> {
        if !knots.windows(2).all(|p| p[0] < p[1]) {
            return None;
        }
        let sections = gather(axis, &knots, &rgb);
        Self::solve(axis, knots, rgb, sections, gather)
    }

    // Each observation touches two adjacent stops. All three channels
    // share one tridiagonal system. The sections return measured from the
    // fitted colors.
    fn solve(
        axis: Frame,
        knots: Vec<f64>,
        mut rgb: Vec<Color>,
        mut sections: Vec<Section>,
        gather: impl Fn(Frame, &[f64], &[Color]) -> Vec<Section>,
    ) -> Option<(Self, Vec<Section>)> {
        let n = knots.len();
        let mut diag = vec![0.; n];
        let mut side = vec![0.; n];
        let mut change = vec![[0.; 3]; n];
        for (j, s) in sections.iter().enumerate() {
            side[j] = s.square[1];
            for (i, b) in [(j, 0), (j + 1, 1)] {
                diag[i] += s.square[2 * b];
                for (v, c) in change[i].iter_mut().zip(s.error[b]) {
                    *v += c;
                }
            }
        }
        for j in 1..n {
            let q = side[j - 1] / diag[j - 1];
            diag[j] -= q * side[j - 1];
            let previous = change[j - 1];
            for (v, c) in change[j].iter_mut().zip(previous) {
                *v -= q * c;
            }
        }
        for j in (0..n).rev() {
            if diag[j] <= 0. || !diag[j].is_finite() {
                return None;
            }
            if j + 1 < n {
                let next = change[j + 1];
                for (v, c) in change[j].iter_mut().zip(next) {
                    *v -= side[j] * c;
                }
            }
            for v in &mut change[j] {
                *v /= diag[j];
            }
        }
        for (s, c) in sections.iter_mut().zip(change.windows(2)) {
            s.lower(c[0].map(|v| -v), c[1].map(|v| -v));
        }
        for (color, c) in rgb.iter_mut().zip(change) {
            *color = from_fn(|k| color[k] + c[k]);
        }
        let energy = |s: &[Section]| s.iter().map(|s| s.energy).sum::<f64>();
        // An exact fit, or a frame whose stops lie far from the samples,
        // cancels most of the digits. Read the samples again to get them
        // back. This keeps at least ten of the sixteen digits.
        if !(energy(&sections) > 1e-6 * sections.iter().map(|s| s.scale).sum::<f64>()) {
            sections = gather(axis, &knots, &rgb);
        }
        let loss = energy(&sections);
        loss.is_finite().then_some((Self { axis, knots, rgb, loss }, sections))
    }

    // Normal equations for moving the axis, and for moving each stop alone.
    fn slopes(&self, sections: &[Section]) -> ([[f64; 4]; 4], [f64; 4], Vec<[f64; 2]>) {
        let mut gram = [[0.; 4]; 4];
        let mut rhs = [0.; 4];
        let mut move_stop = vec![[0.; 2]; self.knots.len()];
        for (j, s) in sections.iter().enumerate() {
            let d = sub(self.rgb[j + 1], self.rgb[j]).map(|v| v / (self.knots[j + 1] - self.knots[j]));
            let w = dot(d, d);
            for i in 0..4 {
                rhs[i] += dot(d, from_fn(|k| s.tint[k][i]));
                for k in 0..4 {
                    gram[i][k] += w * s.gram[i][k];
                }
            }
            for (i, e) in s.error.into_iter().enumerate() {
                move_stop[j + i][0] -= dot(d, e);
                move_stop[j + i][1] += w * s.square[2 * i];
            }
        }
        (gram, rhs, move_stop)
    }

    fn improve(
        mut self,
        mut sections: Vec<Section>,
        calibrate: bool,
        gather: impl Fn(Frame, &[f64], &[Color]) -> Vec<Section>,
        cancel: &AtomicBool,
    ) -> Option<(Self, Vec<Section>)> {
        let n = self.knots.len();
        'passes: for _ in 0..crate::curve_coverage::FIT_PASSES {
            let (mut gram, mut rhs, move_stop) = self.slopes(&sections);
            if !calibrate {
                rhs = [0.; 4];
            } else {
                if matches!(self.axis, Frame::Line(_)) {
                    for (j, row) in gram.iter_mut().enumerate().skip(1) {
                        row[j] = 1.;
                    }
                }
                solve_normal_equations(&mut gram, &mut rhs);
                if !rhs.iter().all(|v| v.is_finite()) {
                    rhs = [0.; 4]
                }
            }
            let mut damping = 1.;
            loop {
                // Each trial can read every sample once.
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let axis = self.axis.advance(rhs, damping);
                let mut knots = self.knots.clone();
                for j in 1..n - 1 {
                    let [v, w] = move_stop[j];
                    if w > 0. {
                        knots[j] += damping * v / w;
                    }
                }
                if !matches!(axis,Frame::Oval([_,_,a,_]) if a<=0.)
                    && let Some((next, sums)) = Self::trial(axis, knots, self.rgb.clone(), &gather)
                    && next.loss < self.loss
                {
                    let gain = self.loss - next.loss;
                    self = next;
                    sections = sums;
                    if gain < 1. / 12. {
                        break 'passes;
                    }
                    break;
                }
                damping *= 0.5;
                if damping < 1. / 255. {
                    break 'passes;
                }
            }
        }
        Some((self, sections))
    }

    // Insert the tent function that recovers the most residual energy.
    // Prefix sums on its two sides give a linear scan of ordered samples.
    fn split(&self, order: &[(f64, Color)]) -> Option<(Vec<f64>, Vec<Color>)> {
        let mut best = 0.;
        let mut next = None;
        for (j, pair) in self.knots.windows(2).enumerate() {
            let (a, b) = (pair[0], pair[1]);
            let points = &order[order.partition_point(|s| s.0 < a)..order.partition_point(|s| s.0 <= b)];
            let scale = 1. / (b - a);
            let error = |t: f64, c: Color| sub(c, mix(self.rgb[j], self.rgb[j + 1], (t - a) * scale));
            let mut left = [0.; 3];
            let mut right = [0.; 3];
            let mut l = 0.;
            let mut r = 0.;
            for &(t, c) in points {
                let e = error(t, c);
                r += (b - t) * (b - t);
                for k in 0..3 {
                    right[k] += (b - t) * e[k]
                }
            }
            for &(t, c) in points {
                let e = error(t, c);
                let (u, v) = (t - a, b - t);
                l += u * u;
                r -= v * v;
                for k in 0..3 {
                    left[k] += u * e[k];
                    right[k] -= v * e[k];
                }
                if u < 0.5 || v < 0.5 {
                    continue;
                }
                let c = from_fn(|k| left[k] / u + right[k] / v);
                let recovered = dot(c, c) / (l / (u * u) + r / (v * v));
                if recovered > best {
                    best = recovered;
                    next = Some((j + 1, t));
                }
            }
        }
        let (j, t) = next?;
        let (mut knots, mut rgb) = (self.knots.clone(), self.rgb.clone());
        knots.insert(j, t);
        rgb.insert(j, self.color(t));
        Some((knots, rgb))
    }

    fn fit(samples: &[Sample], axis: Frame, cancel: &AtomicBool) -> Option<Self> {
        // The axis stays put while stops are added.
        let ordered = Ordered::new(samples, axis);
        let along = |_: Frame, knots: &[f64], rgb: &[Color]| ordered.measure(knots, rgb);
        let ends = [*ordered.points.first()?, *ordered.points.last()?];
        let (mut model, _) = Self::trial(axis, ends.map(|p| p.0).to_vec(), ends.map(|p| p.1).to_vec(), along)?;
        // Inserting a free stop adds a location and three colors. Retain
        // it only with evidence beyond the BIC charge for these parameters.
        let n = (3 * samples.len()) as f64;
        let floor = n / 6.;
        // Match stop selection in native and Wasm builds.
        let stop_price = 4. * libm::log(n);
        while model.loss > floor {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let Some((knots, rgb)) = model.split(&ordered.points) else { break };
            let Some((next, sections)) = Self::trial(axis, knots, rgb, along) else { break };
            let (next, _) = next.improve(sections, false, along, cancel)?;
            if n * libm::log(model.loss / next.loss.max(floor)) <= stop_price {
                break;
            }
            model = next;
        }
        drop(ordered);
        let everywhere = |axis: Frame, knots: &[f64], rgb: &[Color]| measure(samples, axis, knots, rgb);
        let sections = everywhere(axis, &model.knots, &model.rgb);
        let (mut model, mut sections) = model.improve(sections, true, everywhere, cancel)?;
        loop {
            let mut best = None;
            for k in 1..model.knots.len() - 1 {
                if let Some((reduced, fewer)) = without(&model, &sections, k, everywhere) {
                    let reduced = reduced.improve(fewer, true, everywhere, cancel)?;
                    if n * libm::log(reduced.0.loss.max(floor) / model.loss.max(floor)) <= stop_price
                        && best.as_ref().is_none_or(|p: &(Self, _)| reduced.0.loss < p.0.loss)
                    {
                        best = Some(reduced);
                    }
                }
            }
            let Some(fewer) = best else { break };
            (model, sections) = fewer;
        }
        // The search only follows changes in color. Solve the final colors
        // from the samples alone.
        let guess = vec![[0.; 3]; model.knots.len()];
        Some(Self::trial(model.axis, model.knots, guess, everywhere)?.0)
    }
}

fn compatible(im: &OwnedImage, train: &[bool], axis: Frame) -> Option<std::ops::RangeInclusive<f64>> {
    let (mut error, mut count) = (0., 0.);
    // Two disconnected patches can have parallel gradients but different
    // colors. Where their pixel footprints meet the same level, the
    // observed ranges must overlap before searching for gradient stops.
    let mut sections = std::collections::BTreeMap::new();
    let spacing = axis.radius();
    for (i, slopes, smooth) in derivatives(im, train) {
        let (t, g) = axis.coordinate(position(i, im.width));
        let [u, v] = match axis {
            Frame::Line(d) => d,
            Frame::Oval(_) => [g[0], g[1]],
        };
        let norm = u * u + v * v;
        if norm == 0. {
            continue;
        }
        let k = (t / spacing).round();
        if (t - k * spacing).abs() * 2. > u.abs() + v.abs() {
            continue;
        }
        let range = sections.entry(k as i64).or_insert([[0.0f64, 255.0f64]; 3]);
        for (c, [dx, dy]) in slopes.into_iter().enumerate() {
            let color = f64::from(im.bgra[4 * i + c]);
            let spread = 0.5 * (dx.abs() + dy.abs()) + BEND;
            let [lo, hi] = &mut range[c];
            *lo = lo.max(color - spread);
            *hi = hi.min(color + spread);
            if *lo > *hi {
                return None;
            }
            // A thin stroke cannot vote for an axis. It can still
            // contradict the color of a ramp at the same coordinate.
            if !smooth || slopes == [[0.; 2]; 3] {
                continue;
            }
            error += (dx * v - dy * u).powi(2) / norm;
            count += 1.;
        }
    }
    if count == 0. || error > count {
        return None;
    }
    let lo = *sections.first_key_value()?.0 as f64 * spacing;
    let hi = *sections.last_key_value()?.0 as f64 * spacing;
    Some(lo..=hi)
}

pub(super) fn render(im: &OwnedImage, cancel: &AtomicBool) -> Option<Vec<Shade>> {
    let (w, h) = (im.width, im.height);
    let n = w * h;
    let pixel = |i: usize| &im.bgra[4 * i..4 * i + 4];
    let mut rim = std::collections::BTreeMap::new();
    let mut clear = false;
    for i in 0..n {
        if pixel(i)[3] != 255 {
            clear = true;
            break;
        }
        if (i < w || i >= n - w || i % w == 0 || i % w == w - 1) && adjacent(i, w, n).all(|j| pixel(i) == pixel(j)) {
            *rim.entry(pixel(i)).or_insert(0usize) += 1;
        }
    }
    let base = if clear {
        None
    } else {
        rim.into_iter().max_by_key(|&(_, count)| count).map(|(px, _)| [px[0], px[1], px[2]].map(f64::from))
    };
    // A verified parametric gradient can change by less than one
    // byte per pixel. It need not show consecutive integer steps.
    single(im, base, clear, cancel)
        .or_else(|| if clear || cancel.load(Ordering::Relaxed) { None } else { adjoining(im, cancel) })
}

fn single(im: &OwnedImage, base: Option<Color>, clear: bool, cancel: &AtomicBool) -> Option<Vec<Shade>> {
    let (w, h) = (im.width, im.height);
    let n = w * h;
    let pixel = |i: usize| &im.bgra[4 * i..4 * i + 4];
    let read = |i| color(pixel(i));
    let active: Vec<_> = (0..n).map(|i| pixel(i)[3] > 0 && Some(read(i)) != base).collect();
    let core: Vec<_> = (0..n).map(|i| active[i] && adjacent(i, w, n).all(|j| active[j])).collect();
    // A clipped edge can cross the outer row. There the stencil repeats
    // the center, which cannot count as evidence for full coverage.
    let inside = |i: usize| core[i] && neighbors(i, w, n).into_iter().all(|j| j != i && core[j]);
    let (trial, fit) = exposed(im, inside)?.fit(cancel)?;
    let mut coverage = Vec::with_capacity(n);
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for (i, &covered) in active.iter().enumerate() {
        if !covered {
            coverage.push(0.);
            continue;
        }
        let t = trial.axis.coordinate(position(i, w)).0;
        lo = lo.min(t);
        hi = hi.max(t);
        let c = trial.color(t);
        let bg = base.unwrap_or([0.; 3]);
        let observed = sub(read(i), bg);
        let direction = sub(c, bg);
        let alpha = if clear {
            f64::from(pixel(i)[3]) / 255.
        } else if base.is_some() && !inside(i) {
            project(read(i), bg, c).1
        } else {
            1.
        };
        if !trial.explains(t, sub(observed, direction.map(|v| alpha * v))) {
            return None;
        }
        coverage.push(alpha);
    }
    let paint = trial.export(&fit, lo, hi)?;
    let mut shades = Vec::new();
    let sheet = || vec![canvas(w, h)];
    if let Some(c) = base {
        shades.push(Shade::solid(sheet(), bgra(c, 1.)))
    }
    let rings = if clear || base.is_some() { contour::outline(&coverage, w) } else { sheet() };
    if rings.is_empty() {
        return None;
    }
    shades.push(Shade::gradient(rings, paint));
    Some(shades)
}

struct Exposure {
    axes: Vec<(Frame, std::ops::RangeInclusive<f64>)>,
    fit: Vec<Sample>,
    check: Vec<Sample>,
}

fn exposed(im: &OwnedImage, inside: impl Fn(usize) -> bool) -> Option<Exposure> {
    let w = im.width;
    let n = w * im.height;
    let pixel = |i: usize| &im.bgra[4 * i..4 * i + 4];
    let read = |i: usize| color(pixel(i));
    let mut train = vec![false; n];
    for (i, used) in train.iter_mut().enumerate() {
        if !inside(i) {
            continue;
        }
        // Alpha measures area only for a fully opaque pigment. Translucent
        // interiors need a separate opacity model.
        if pixel(i)[3] != 255 {
            return None;
        }
        *used = spatial_fold(i % w, i / w) < 2;
    }
    let axes: Vec<_> =
        frames(im, &train).into_iter().filter_map(|axis| Some((axis, compatible(im, &train, axis)?))).collect();
    if axes.is_empty() {
        return None;
    }
    let sample = |i| Sample { p: position(i, w), c: read(i) };
    let fit: Vec<_> = (0..n).filter(|&i| train[i]).map(sample).collect();
    let check: Vec<_> = (0..n).filter(|&i| spatial_fold(i % w, i / w) == 2 && inside(i)).map(sample).collect();
    if check.len().min(fit.len()) < COEFFICIENTS {
        return None;
    }
    Some(Exposure { axes, fit, check })
}

impl Exposure {
    fn fit(self, cancel: &AtomicBool) -> Option<(Profile, Vec<Sample>)> {
        let Self { axes, fit, check } = self;
        let mut proposals =
            axes.into_iter().filter_map(|(axis, _)| Profile::fit(&fit, axis, cancel)).collect::<Vec<_>>();

        let score = |r: &Profile| {
            let n = (fit.len() * 3) as f64;
            let size = match r.axis {
                Frame::Line(_) => 1.,
                _ => 4.,
            } + 4. * r.knots.len() as f64;
            n * libm::log(r.loss.max(n / 6.)) + size * libm::log(n)
        };
        proposals.sort_by(|a, b| score(a).total_cmp(&score(b)));
        let trial = proposals.into_iter().next()?;
        let mut e = 0.;
        for s in &check {
            let error = sub(trial.color(trial.axis.coordinate(s.p).0), s.c);
            e += dot(error, error);
            if error.into_iter().any(|v| v.abs() > BEND) {
                return None;
            }
        }
        if e > 3. * check.len() as f64 {
            return None;
        }
        Some((trial, fit))
    }
}

const BACK: u8 = 1;
const FRONT: u8 = 2;

fn interior(support: &[u8], i: usize, w: usize) -> bool {
    neighbors(i, w, support.len()).into_iter().all(|k| support[k] == support[i])
}

// Fit each paint on its own exposed interior. A solid color and a
// shaded one are already handled by single. Here both need independent
// slopes, and their printed colors must explain every mixture.
fn adjoining(im: &OwnedImage, cancel: &AtomicBool) -> Option<Vec<Shade>> {
    let (w, h) = (im.width, im.height);
    let n = w * h;
    let pixels = im.bgra.as_chunks::<4>().0;
    let read = |i: usize| color(&pixels[i]);
    // Use the same one-cell color variation as the local tone model.
    let mut interiors: Vec<_> = (0..n)
        .map(|i| adjacent(i, w, n).all(|j| (0..3).all(|k| pixels[i][k].abs_diff(pixels[j][k]) <= STEP as u8)))
        .collect();
    let groups = components(&interiors, w);
    let [back, front, ..] = &groups[..] else { return None };
    // Both training and check pixels must resolve the smaller fit.
    if front.len() < 2 * COEFFICIENTS {
        return None;
    }
    let mut support = vec![0; n];
    for (side, group) in [(BACK, back), (FRONT, front)] {
        for &i in group {
            support[i] = side
        }
    }
    let paint = |side| exposed(im, |i| support[i] == side && interior(&support, i, w));
    // Both paints must have a consistent axis before either can earn stops.
    let front_fit = paint(FRONT)?;
    let back_fit = paint(BACK)?;
    if groups.len() > 2 {
        // Mixtures cannot invent a new channel extreme or a new difference
        // between channels. Outside the observed span a slope can continue.
        let features = |i| {
            let [b, g, r] = read(i);
            [b, g, r, (g - b) / 2., (r - g) / 2., (b - r) / 2.]
        };
        let mut range = [[255.0_f64, -255.0_f64]; 6];
        for &i in back.iter().chain(front) {
            for ([lo, hi], x) in range.iter_mut().zip(features(i)) {
                *lo = lo.min(x - BEND);
                *hi = hi.max(x + BEND);
            }
        }
        let measured = |field: &Exposure, i| {
            field.axes.iter().all(|(axis, domain)| domain.contains(&axis.coordinate(position(i, w)).0))
        };
        for &i in groups[2..].iter().flatten() {
            if features(i).into_iter().zip(range).any(|(x, [lo, hi])| x < lo || x > hi)
                && measured(&front_fit, i)
                && measured(&back_fit, i)
            {
                return None;
            }
        }
    }
    let (fore, front_samples) = front_fit.fit(cancel)?;
    let (paper, back_samples) = back_fit.fit(cancel)?;
    let mut spans = |profile: &Profile, fit: &[Sample], region: &[usize], other: &Profile| {
        // A foreground stroke can split one sheet of paper into separate
        // pieces. Extend its slope only over a complete, matching interior.
        // The fit must still resolve both endpoints from its own samples.
        let coordinate = |i| profile.axis.coordinate(position(i, w)).0;
        let same = groups[2..]
            .iter()
            .filter(|group| group.iter().all(|&i| distance(read(i), profile.color(coordinate(i))) <= BEND));
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        interiors.fill(false);
        for &i in region.iter().chain(same.flatten()) {
            for j in adjacent(i, w, n) {
                if interiors[j] {
                    continue;
                }
                interiors[j] = true;
                let t = coordinate(j);
                lo = lo.min(t);
                hi = hi.max(t);
            }
        }
        // Beyond the visible sheet the gradient can stop, or continue
        // into a tip or a separate mark. Only an observation that the
        // other paint cannot explain provides evidence for continuing.
        let (mut left, mut right) = (lo, hi);
        for (i, &side) in support.iter().enumerate() {
            if side != 0 && interior(&support, i, w) {
                continue;
            }
            let point = position(i, w);
            let t = profile.axis.coordinate(point).0;
            if (t < left || t > right) && distance(other.color(other.axis.coordinate(point).0), read(i)) > BEND {
                left = left.min(t);
                right = right.max(t);
            }
        }
        let ends = |observed, extended| std::iter::once(observed).chain((extended != observed).then_some(extended));
        let mut paints = Vec::new();
        for l in ends(lo, left) {
            for r in ends(hi, right) {
                if let Some(paint) = profile.export(fit, l, r) {
                    paints.push((((lo - l) + (r - hi)) / (hi - lo), paint));
                }
            }
        }
        paints
    };
    let foregrounds = spans(&fore, &front_samples, front, &paper);
    let backgrounds = spans(&paper, &back_samples, back, &fore);
    drop((groups, front_samples, back_samples));

    // In a tie prefer the least extrapolation relative to each observed span.
    let mut pairs = Vec::with_capacity(foregrounds.len() * backgrounds.len());
    for (da, a) in &backgrounds {
        for (db, b) in &foregrounds {
            pairs.push((da + db, a, b));
        }
    }
    pairs.sort_by(|x, y| x.0.total_cmp(&y.0));
    // A clipped gradient can look like a translucent or too-short stroke.
    // Compare the actual printed colors after placing the rounded paths.
    let mut prints = pairs
        .into_iter()
        .take_while(|_| !cancel.load(Ordering::Relaxed))
        .filter_map(|(_, a, b)| Some((a, print_pair(im, &support, &mut interiors, a, b)?)));
    let first = prints.next()?;
    let Some(second) = prints.next() else { return (!cancel.load(Ordering::Relaxed)).then_some(first.1) };
    let mut page = contour::Areas::new(w, h);
    let mut predicted = Vec::with_capacity(n);
    let mut best = None;
    let mut error = f64::INFINITY;
    for (a, scene) in [first, second].into_iter().chain(prints) {
        predicted.extend((0..n).map(|i| {
            let [x, y] = position(i, w);
            color(&a.at(x, y))
        }));
        for shade in &scene[1..] {
            let super::ShadePaint::Gradient(paint) = &shade.paint else { unreachable!() };
            for (i, s) in page.cells(&shade.rings) {
                if s != 0. {
                    let [x, y] = position(i, w);
                    let q = paint.at(x, y);
                    predicted[i] = mix(predicted[i], color(&q), s.abs() * f64::from(q[3]) / 255.);
                }
            }
        }
        let residual = predicted
            .drain(..)
            .enumerate()
            .map(|(i, c)| {
                let d = sub(c, read(i));
                dot(d, d)
            })
            .sum::<f64>();
        if residual < error {
            best = Some(scene);
            error = residual;
        }
    }
    if cancel.load(Ordering::Relaxed) { None } else { best }
}

fn print_pair(
    im: &OwnedImage,
    support: &[u8],
    distinct: &mut [bool],
    a: &Gradient,
    b: &Gradient,
) -> Option<Vec<Shade>> {
    let (w, h) = (im.width, im.height);
    let n = w * h;
    let pixels = im.bgra.as_chunks::<4>().0;
    let mut pure = Vec::with_capacity(n);
    let mut area = Vec::with_capacity(n);
    for (i, &side) in support.iter().enumerate() {
        let [x, y] = position(i, w);
        let u = color(&a.at(x, y));
        let v = color(&b.at(x, y));
        let p = color(&pixels[i]);
        let compatible = (u8::from(distance(p, u) <= BEND) * BACK) | (u8::from(distance(p, v) <= BEND) * FRONT);
        // A faint mark can enter a color group at its edge. Every
        // sample used to fit or check the paint must agree directly.
        let t = match side & compatible {
            BACK => 0.,
            FRONT => 1.,
            _ if side != 0 && interior(support, i, w) => return None,
            _ => {
                let t = project(p, u, v).1;
                if distance(p, mix(u, v, t)) > BEND {
                    return None;
                }
                t
            }
        };
        pure.push(compatible);
        area.push(t);
    }
    let mut marks = Vec::new();
    let contrast = |i| {
        let [x, y] = position(i, w);
        distance(color(&a.at(x, y)), color(&b.at(x, y)))
    };
    // Trace an entire mark between samples of the same substrate. A
    // saturated pixel in the middle must not divide it into ragged pieces.
    for (paper, bg, ink) in [(BACK, 0., b), (FRONT, 1., a)] {
        for (v, &side) in distinct.iter_mut().zip(&pure) {
            *v = side & paper == 0;
        }
        let measure = |ids: &[usize]| {
            super::ink::film(
                ids,
                w,
                h,
                |i| pure[i] & paper != 0,
                |i| {
                    let [x, y] = position(i, w);
                    (project(color(&pixels[i]), color(&a.at(x, y)), color(&b.at(x, y))).1 - bg).abs()
                },
                contrast,
            )
        };
        // A patch anchored by its own pure interior is a painted
        // shape, even if a detached mark touches one of its corners.
        for i in 0..n {
            if distinct[i] && support[i] & pure[i] != 0 {
                take_component(distinct, i, |j| neighbors(j, w, n));
            }
        }
        let (u, v) = if paper == BACK { (a, b) } else { (b, a) };
        let bounds = |i| {
            let [x, y] = position(i, w);
            let lo = color(&u.at(x, y));
            let d = sub(color(&v.at(x, y)), lo);
            let k = (0..3).max_by(|&i, &j| d[i].abs().total_cmp(&d[j].abs())).unwrap();
            if d[k] == 0. {
                return [0., 1.];
            }
            // Source rounding and the weighted endpoint colors each
            // contribute at most half a byte on the strongest channel.
            let amount = (color(&pixels[i])[k] - lo[k]) * d[k].signum();
            [amount - 1., amount + 1.].map(|s| (s / d[k].abs()).clamp(0., 1.))
        };
        let required = |ids: &[usize]| {
            ids.iter().all(|&i| pure[i] == 0) || ids.iter().any(|&i| support[i] != 0 && support[i] & pure[i] == 0)
        };
        let measured = super::ink::separate(distinct, w, bounds, required, measure)?;
        for (band, (ring, opacity)) in measured {
            let mut mark = ink.clone();
            for (_, v) in &mut mark.stops {
                v[3] = opacity;
            }
            for i in band {
                area[i] = bg;
                pure[i] = paper;
            }
            marks.push(Shade::gradient(vec![ring], mark));
        }
    }

    // Only a resolved mark can contradict its substrate. Otherwise
    // a reversal in the light could move an edge just because its gray
    // levels also admit a mixture of the two paints.
    if support.iter().zip(&pure).any(|(&side, &paint)| side != 0 && side & paint == 0) {
        return None;
    }
    let rings = contour::outline(&area, w);
    if rings.is_empty() {
        return None;
    }
    let mut scene = vec![Shade::gradient(vec![canvas(w, h)], a.clone()), Shade::gradient(rings, b.clone())];
    scene.extend(marks);
    Some(scene)
}

// A derivative reads the center and its four neighbors. Require agreement
// between two disjoint stencils. Their centers must be more than two steps
// apart in Manhattan distance, the larger span of x + y and x - y.
fn section_tone(samples: &mut [(f64, usize)], w: usize) -> Option<f64> {
    let mid = samples.len() / 2;
    let even = samples.len().is_multiple_of(2);
    let (left, high, _) = samples.select_nth_unstable_by(mid, |a, b| a.0.total_cmp(&b.0));
    // A tied section must not favor the brighter of two paints. The
    // midpoint still needs independent supporting stencils below.
    let v = if even {
        let low = left.iter().map(|sample| sample.0).fold(f64::NEG_INFINITY, f64::max);
        (low + high.0) / 2.
    } else {
        high.0
    };
    let mut bounds = [(isize::MAX, isize::MIN); 2];
    for &(c, i) in samples.iter() {
        if (v - c).abs() > BEND {
            continue;
        }
        let (x, y) = ((i % w) as isize, (i / w) as isize);
        for (u, (lo, hi)) in [x + y, x - y].into_iter().zip(&mut bounds) {
            *lo = (*lo).min(u);
            *hi = (*hi).max(u);
            if *hi - *lo > 2 {
                return Some(v);
            }
        }
    }
    None
}

// The same paint can be visible on either side of an occluder. Measure
// its direction on the smooth parts, then vote for a tone at each
// cross-section. A sharp overprint contributes neither a direction nor
// enough votes to move a whole section to its color.
pub(super) fn underpaint(
    f: &super::spectrum::Field,
    w: usize,
    cancel: &AtomicBool,
) -> Option<(Gradient, Vec<f64>, Vec<f64>)> {
    let n = f.tone.len();
    let mut gram = [0., 0.];
    let mut samples = Vec::new();
    let mut check = Vec::new();
    for (i, &v) in f.tone.iter().enumerate() {
        if f.coverage[i] <= 0.5 {
            continue;
        }
        let fold = spatial_fold(i % w, i / w);
        let side = neighbors(i, w, n);
        if side.iter().any(|&j| j == i || f.coverage[j] <= 0.5 || spatial_fold(j % w, j / w) / 2 != fold / 2) {
            continue;
        }
        let [l, r, t, b] = side.map(|j| f.tone[j]);
        if (v - l) * (r - v) <= 0. && (v - t) * (b - v) <= 0. {
            continue;
        }
        if (l + r - 2. * v).abs() > BEND || (t + b - 2. * v).abs() > BEND {
            continue;
        }
        let (x, y) = ((r - l) / 2., (b - t) / 2.);
        let norm = x * x + y * y;
        if norm == 0. {
            continue;
        }
        if fold == 2 {
            check.push(i)
        }
        if fold >= 2 {
            continue;
        }
        gram[0] += (x * x - y * y) / norm;
        gram[1] += 2. * x * y / norm;
        samples.push((i, x, y))
    }
    if check.len().min(samples.len()) < COEFFICIENTS {
        return None;
    }
    let angle = 0.5 * libm::atan2(gram[1], gram[0]);
    let (a, b) = (libm::cos(angle), libm::sin(angle));
    let frame = Frame::Line([a, b]);
    let at = |i: usize| frame.coordinate(position(i, w)).0;
    let mut bins = std::collections::BTreeMap::<i64, Vec<(f64, usize)>>::new();
    for &(i, x, y) in &samples {
        // Only a derivative consistent with that direction can vote.
        if (b * x - a * y).abs() > 1. {
            continue;
        }
        let t = at(i);
        let k = t.round();
        bins.entry(k as i64).or_default().push((f.tone[i] + (k - t) * (a * x + b * y), i));
    }
    let mut votes = Vec::with_capacity(bins.len());
    for (k, mut values) in bins {
        let Some(v) = section_tone(&mut values, w) else { continue };
        votes.push(Sample { p: [a * k as f64, b * k as f64], c: [v; 3] });
    }
    if votes.len() < COEFFICIENTS {
        return None;
    }
    let knots: Vec<_> = votes.iter().map(|s| frame.coordinate(s.p).0).collect();
    let voted = |t: f64| {
        let (j, u) = interval(t, &knots);
        mix(votes[j].c, votes[j + 1].c, u)[0]
    };
    if check.iter().filter(|&&i| (f.tone[i] - voted(at(i))).abs() <= BEND).count() * 2 <= check.len() {
        return None;
    }
    let train = |whole: &mut Vec<Sample>, profile: &Profile, axis: Frame| {
        whole.clear();
        for &(i, dx, dy) in &samples {
            let p = position(i, w);
            if (b * dx - a * dy).abs() <= 1. && (profile.color(axis.coordinate(p).0)[0] - f.tone[i]).abs() <= BEND {
                whole.push(Sample { p, c: [f.tone[i]; 3] });
            }
        }
    };
    let first = Profile::fit(&votes, frame, cancel)?;
    let mut whole = Vec::new();
    train(&mut whole, &first, frame);
    let gather = |axis: Frame, knots: &[f64], rgb: &[Color]| measure(&whole, axis, knots, rgb);
    let (start, sections) = Profile::trial(frame, first.knots, first.rgb, gather)?;
    let (mut profile, _) = start.improve(sections, true, gather, cancel)?;
    let axis = profile.axis;
    let at = |i: usize| axis.coordinate(position(i, w)).0;
    let extent = |p: &Profile| {
        let mut knots = p.knots.clone();
        let last = knots.len() - 1;
        for &(i, _, _) in &samples {
            let t = at(i);
            if (f.tone[i] - p.color(t)[0]).abs() <= BEND {
                knots[0] = knots[0].min(t - 1.);
                knots[last] = knots[last].max(t + 1.);
            }
        }
        knots
    };
    let mut knots = extent(&profile);
    let span = profile.measured_span(&whole, &knots, check.iter().map(|&i| (at(i), f.tone[i])))?;
    if span != (0..=knots.len() - 1) {
        profile.knots = profile.knots[span.clone()].to_vec();
        profile.rgb = profile.rgb[span].to_vec();
        // Removing a stop changes which cells agree with the outer
        // slopes. Recheck the precision at their new exposed ends.
        train(&mut whole, &profile, axis);
        knots = extent(&profile);
        if !profile.resolved_slopes(&whole, &knots).all(|ok| ok) {
            return None;
        }
    }
    let (lo, hi) = (knots[0], knots[knots.len() - 1]);
    let color = |k: f64| f.palette[k.round().clamp(0., (f.palette.len() - 1) as f64) as usize];
    let tones: Vec<_> = knots.iter().map(|&t| profile.color(t)[0].clamp(0., (f.palette.len() - 1) as f64)).collect();
    // A pigment's rank locates the stop but the nearest observed color
    // can come from edge mixtures. Fit RGB across the whole exposed slope.
    for sample in &mut whole {
        sample.c = color(sample.c[0]);
    }
    let guess = knots.iter().map(|&t| color(profile.color(t)[0])).collect();
    let (calibrated, _) =
        Profile::trial(profile.axis, knots, guess, |axis, knots, rgb| measure(&whole, axis, knots, rgb))?;
    let stops: Vec<_> =
        calibrated.knots.iter().zip(calibrated.rgb).map(|(&t, c)| ((t - lo) / (hi - lo), bgra(c, 1.))).collect();
    let tone = |i| interval(at(i).clamp(lo, hi), &calibrated.knots);
    let mut loss = 0.;
    let mut count = 0;
    let mut tints = Vec::with_capacity(n);
    let mut baseline = Vec::with_capacity(n);
    for i in 0..n {
        let (j, u) = tone(i);
        let c = mix(super::spectrum::color(&stops[j].1), super::spectrum::color(&stops[j + 1].1), u);
        let g = (1. - u) * tones[j] + u * tones[j + 1];
        baseline.push(g);
        let pixel = color(f.tone[i]);
        let sign = if f.tone[i] < g { -1. } else { 1. };
        let end = if sign > 0. { f.palette.len() - 1 } else { 0 };
        let (error, alpha) = project(pixel, c, f.palette[end]);
        if f.coverage[i] > 0.5 {
            loss += error;
            count += 1;
        }
        let visible = sub(pixel, c).into_iter().any(|e| e.abs() > BEND);
        tints.push(if visible { sign * alpha } else { 0. });
    }
    let step = super::spectrum::STEP;
    if loss > count as f64 * step * step / 12. {
        return None;
    }
    Some((Gradient { axis: profile.axis.axis(lo, hi).1, stops }, baseline, tints))
}
#[cfg(test)]
mod tests {
    use super::super::ShadePaint;
    use super::*;
    #[test]
    fn one_patch_cannot_introduce_a_stop_beyond_the_ramp() {
        let w = 64;
        let mut f = super::super::spectrum::Field {
            palette: (0..256).map(|t| [t as f64; 3]).collect(),
            tone: Vec::new(),
            coverage: Vec::new(),
        };
        for y in 0..48 {
            for x in 0..w {
                let occluded = x >= 31;
                // Only two adjacent derivatives see the overprint. Each
                // stencil reuses the other's center, so they give one vote.
                let ink = (34..37).contains(&x) && (2..6).contains(&y);
                f.coverage.push(if occluded && !ink { 0. } else { 1. });
                f.tone.push(if ink { 100. } else { 20. } + x as f64);
            }
        }
        let (ramp, values, _) = underpaint(&f, w, &AtomicBool::new(false)).expect("exposed gradient");
        assert_eq!(ramp.stops.len(), 2);
        assert!((values[18] - 38.).abs() <= 0.5);
    }

    #[test]
    fn estimate_stop_color_from_the_exposed_slope() {
        let w = 64;
        let mut f = super::super::spectrum::Field {
            palette: (0..256).map(|t| [t as f64; 3]).collect(),
            tone: (0..w * w).map(|i| (20 + i % w) as f64).collect(),
            coverage: vec![1.; w * w],
        };
        // At the rim a second paint mixes to the same rank as the end of the ramp.
        f.palette[20] = [24., 18., 18.];
        let (ramp, _, _) = underpaint(&f, w, &AtomicBool::new(false)).unwrap();
        assert_eq!(ramp.stops.len(), 2);
        assert_eq!(ramp.stops[0].1, [20, 20, 20, 255]);
    }

    // Visit every sample for every quantity, as the definitions read.
    fn assert_matches_samples(samples: &[Sample], model: &Profile, sections: &[Section], calibrated: bool) {
        let near = |a: f64, b: f64, scale: f64| assert!((a - b).abs() <= 1e-9 * scale.max(1.), "{a} {b} {scale}");
        let n = model.knots.len();
        let mut loss = 0.;
        // The best color of a stop leaves no residual on its own weight.
        let mut left = vec![[0.; 3]; n];
        let mut gram = [[0.; 4]; 4];
        let mut rhs = [0.; 4];
        let mut stops = vec![[0.; 2]; n];
        for s in samples {
            let (t, row) = model.axis.coordinate(s.p);
            let (j, u) = interval(t, &model.knots);
            let e = sub(s.c, model.color(t));
            let d = sub(model.rgb[j + 1], model.rgb[j]).map(|v| v / (model.knots[j + 1] - model.knots[j]));
            loss += dot(e, e);
            for (i, v) in [(j, 1. - u), (j + 1, u)] {
                stops[i][0] -= dot(d, e) * v;
                stops[i][1] += dot(d, d) * v * v;
                for k in 0..3 {
                    left[i][k] += v * e[k];
                }
            }
            for i in 0..4 {
                rhs[i] += dot(d, e) * row[i];
                for k in 0..4 {
                    gram[i][k] += dot(d, d) * row[i] * row[k];
                }
            }
        }
        let count = samples.len() as f64;
        near(loss, model.loss, count);
        left.into_iter().flatten().for_each(|v| near(v, 0., 255. * count));
        let (g, r, m) = model.slopes(sections);
        for (a, b) in m.into_iter().zip(stops) {
            near(a[0], b[0], count);
            near(a[1], b[1], count);
        }
        if calibrated {
            for i in 0..4 {
                near(r[i], rhs[i], (gram[i][i] * count).sqrt());
                for k in 0..4 {
                    near(g[i][k], gram[i][k], (gram[i][i] * gram[k][k]).sqrt());
                }
            }
        }
    }

    #[test]
    fn section_sums_reproduce_the_fit_to_every_sample() {
        let w = 90;
        let samples: Vec<_> = (0..w * w)
            .filter(|&i| spatial_fold(i % w, i / w) < 2)
            .map(|i| {
                let p @ [x, y] = position(i, w);
                let wave = 127.5 + 120. * libm::sin((x + 0.4 * y) / 9.);
                Sample { p, c: [wave, 255. - wave / 2., x + y].map(f64::round) }
            })
            .collect();
        for axis in [Frame::Line([0.8, 0.6]), Frame::Oval([31.3, -12.6, 1.2, 0.3])] {
            let ordered = Ordered::new(&samples, axis);
            assert!(ordered.runs.len() > 8);
            let ends = [ordered.points[0].0, ordered.points[samples.len() - 1].0];
            let at = |u: f64| ends[0] + u * (ends[1] - ends[0]);
            // One interval covers many whole runs and one lies inside a run.
            let knots = vec![at(0.), at(0.1), at(0.105), at(0.4), at(0.9), at(1.)];
            let (model, sections) = Profile::trial(axis, knots.clone(), vec![[90.; 3]; 6], |_, k, rgb| ordered.measure(k, rgb)).unwrap();
            assert_matches_samples(&samples, &model, &sections, false);
            let gather = |axis: Frame, k: &[f64], rgb: &[Color]| measure(&samples, axis, k, rgb);
            let (model, sections) = Profile::trial(axis, knots, vec![[90.; 3]; 6], gather).unwrap();
            assert_matches_samples(&samples, &model, &sections, true);
            // Each step of the search starts from the sums of the last one.
            let (model, sections) = model.improve(sections, true, gather, &AtomicBool::new(false)).unwrap();
            assert_matches_samples(&samples, &model, &sections, true);
            for k in 1..model.knots.len() - 1 {
                let (reduced, fewer) = without(&model, &sections, k, gather).unwrap();
                assert_matches_samples(&samples, &reduced, &fewer, true);
            }
        }
    }

    // A nearly straight ramp can propose a center far outside the page. Its
    // stops then lie far from every sample and the sums cancel. The loss
    // must stay that of the samples, or a wrong frame looks perfect.
    #[test]
    fn a_distant_center_does_not_look_like_an_exact_fit() {
        let samples: Vec<_> = (0..1024)
            .map(|i| {
                let p @ [x, y] = position(i, 32);
                Sample { p, c: [(2. * x + libm::sin(y)).round(), y, 90.] }
            })
            .collect();
        let axis = Frame::Oval([1e5, -1e5, 1., 0.]);
        let gather = |axis: Frame, k: &[f64], rgb: &[Color]| measure(&samples, axis, k, rgb);
        let guess = vec![[40., 20., 80.]; 2];
        let (model, _) = Profile::trial(axis, vec![0.5, 34.], guess, gather).unwrap();
        let direct = samples
            .iter()
            .map(|s| sub(s.c, model.color(axis.coordinate(s.p).0)))
            .map(|e| dot(e, e))
            .sum::<f64>();
        assert!(direct > 1. && (model.loss / direct - 1.).abs() < 1e-9, "{} {direct}", model.loss);
    }

    #[test]
    fn cancelled_stop_search_discards_the_proposal() {
        let samples: Vec<_> = (0..64)
            .map(|i| {
                let x = i as f64;
                Sample { p: [x, 0.], c: [(x - 22.).abs(), 3. * x, 72.] }
            })
            .collect();
        let axis = Frame::Line([1., 0.]);
        let cancel = AtomicBool::new(false);
        assert!(Profile::fit(&samples, axis, &cancel).is_some());
        cancel.store(true, Ordering::Relaxed);
        assert!(Profile::fit(&samples, axis, &cancel).is_none());
    }
    fn panel(paint: impl Fn(f64, f64) -> Color) -> OwnedImage {
        let (w, h) = (82, 73);
        let mut bgra = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let [x, y] = position(y * w + x, w);
                let base = [67., 35., 88.];
                let v = ((x - 42.).powi(2) + (y - 36.).powi(2)).sqrt();
                let a = (31. - v).clamp(0., 1.);
                let c = paint(x, y);
                let ink = std::array::from_fn(|i| a * c[i] + (1. - a) * base[i]);
                bgra.extend(super::bgra(ink, 1.));
            }
        }
        OwnedImage { width: w, height: h, bgra }
    }
    #[test]
    fn clipped_pixels_do_not_measure_the_opaque_gradient() {
        let w = 64;
        let mut pixels = Vec::new();
        for p in 0..w * w {
            let [x, y] = position(p, w);
            // The top edge crosses one row every eight columns. Integrate
            // the linear color times the covered height across each cell.
            let a = (y + 0.5 - (x - 32.) / 8.).clamp(0., 1.);
            let moment = if a > 0. && a < 1. { 2. / (12. * 8.) } else { 0. };
            let gray = 32. + a * (32. + 2. * x) - moment;
            pixels.extend(bgra([gray; 3], 1.));
        }
        let source = OwnedImage { width: w, height: w, bgra: pixels };
        let layers = render(&source, &AtomicBool::new(false)).expect("one continuous gradient on gray");
        assert_eq!(layers.len(), 2);
        assert!(matches!(layers[1].paint, ShadePaint::Gradient(_)));
    }

    #[test]
    fn reversed_shading_uses_one_paint_and_a_single_silhouette() {
        for center in [false, true] {
            let picture = panel(|x, y| {
                let t = if center {
                    libm::hypot(0.81 * (x - 39.) + 0.29 * (y - 34.), y - 34.)
                } else {
                    (x + 0.43 * y) * 0.48
                };
                let distance = (t - 17.).abs();
                [67. + distance * 3., 203. - distance * 4., 77. + distance]
            });
            let model = render(&picture, &AtomicBool::new(false)).expect("continuous paint");
            assert_eq!(model.len(), 2);
            let shade = &model[1];
            assert_eq!(shade.rings.len(), 1);
            let ShadePaint::Gradient(ramp) = &shade.paint else { panic!("expected gradient") };
            assert_eq!(matches!(ramp.axis, Axis::Radial(_)), center);
            assert_eq!(ramp.stops.len(), 3);
        }
    }

    #[test]
    fn one_gradient_cannot_join_different_paints_or_erase_a_hard_stripe() {
        for stripe in [false, true] {
            let im = panel(|x, y| {
                if stripe && x > 46. && x < 49. {
                    [14., 93., 217.]
                } else if !stripe && y > 31. {
                    [95. + x, 25. + y, 128.]
                } else {
                    [51. + y * 2., 222. - y, 151.]
                }
            });
            assert!(render(&im, &AtomicBool::new(false)).is_none());
        }
    }
    #[test]
    fn use_measured_coverage_for_a_shaded_cutout() {
        let w = 48;
        let mut picture = OwnedImage { width: w, height: w, bgra: Vec::new() };
        for i in 0..w * w {
            let [x, y] = position(i, w);
            let d = libm::hypot(x - 24., y - 24.);
            let a = (20. - d).clamp(0., 1.);
            let c = [16. + x * 3., 130., 239. - x * 2.].map(|v| v * a);
            picture.bgra.extend(super::bgra(c, a));
        }
        let shades = render(&picture, &AtomicBool::new(false)).expect("an exposed paint with an alpha edge");
        assert_eq!(shades.len(), 1);
        assert!(matches!(shades[0].paint, ShadePaint::Gradient(_)));
        let coverage = contour::coverage(&shades[0].rings, w, w);
        assert_eq!(coverage[0], 0.);
        assert_eq!(coverage[24 * w + 24], 1.);
        let error = coverage
            .iter()
            .zip(picture.bgra.as_chunks::<4>().0)
            .map(|(v, p)| (v - f64::from(p[3]) / 255.).abs())
            .sum::<f64>();
        assert!(
            error < 2. * std::f64::consts::PI * 20. / crate::curve_coverage::PATH_UNITS,
            "mean displacement exceeds the output grid, {error}"
        );
        // An extended translucent area is not an edge of opaque paint.
        for pixel in picture.bgra.as_chunks_mut::<4>().0.iter_mut().skip(18 * w).take(4 * w) {
            for c in pixel {
                *c /= 2;
            }
        }
        assert!(render(&picture, &AtomicBool::new(false)).is_none());
    }
    #[test]
    fn a_thin_stripe_outside_the_gradient_is_a_separate_paint() {
        let mut im = panel(|x, _| [51. + x * 2., 222. - x, 151.]);
        assert!(render(&im, &AtomicBool::new(false)).is_some());
        // This strip is too narrow to supply any interior gradient samples.
        for y in 10..42 {
            let j = 4 * (y * im.width + 3);
            im.bgra[j..j + 4].copy_from_slice(&[21, 195, 254, 255]);
        }
        assert!(render(&im, &AtomicBool::new(false)).is_none());
    }
    #[test]
    fn each_ramp_needs_samples_that_resolve_both_ends() {
        let row: Vec<_> = (1..7)
            .map(|i| {
                let x = f64::from(i) + 0.5;
                Sample { p: [x, 0.5], c: [x, 2. * x, 3. * x] }
            })
            .collect();
        let line = Frame::Line([1., 0.]);
        let ramp = Profile::estimate(&row, line, vec![1.5, 6.5]).unwrap();
        assert!(ramp.evidenced(&row, 0.5, 7.5));
        assert!(!ramp.evidenced(&row, 0.5, 8.5));
        // A connected spline can fit this step exactly by inventing a
        // narrow transition. No independent pixel observes that slope.
        let mut steps = row.repeat(8);
        for s in &mut steps {
            s.c = if s.p[0] < 4. { [0.; 3] } else { [255.; 3] };
        }
        let split = Profile::estimate(&steps, line, vec![1.5, 3.75, 4.25, 6.5]).unwrap();
        assert!(split.loss < 1. / 12.);
        assert!(!split.evidenced(&steps, 1.5, 6.5));
    }
    #[test]
    fn constant_regions_and_discontinuities_do_not_establish_a_ramp() {
        let w = 64;
        let mut im = OwnedImage { width: w, height: w, bgra: Vec::new() };
        for i in 0..w * w {
            let b = if i / w < w / 2 { [28, 82, 91, 255] } else { [68, 154, 31, 255] };
            im.bgra.extend(b);
        }
        let training = vec![true; w * w];
        assert!(frames(&im, &training).is_empty());
        im.bgra[(w * 5 + 4) * 4] = 255;
        assert!(frames(&im, &training).is_empty());
        // A measured ramp on the same support still has an axis.
        for (i, p) in im.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            p[0] = 23 + (i / w) as u8 * 2;
        }
        assert!(!frames(&im, &training).is_empty());
    }
    #[test]
    fn parallel_surfaces_can_disagree_at_the_same_position() {
        let w = 64;
        let mut im = OwnedImage { width: w, height: w, bgra: Vec::new() };
        let mut train = Vec::new();
        for i in 0..w * w {
            let y = i / w;
            im.bgra.extend([16 + (i % w) as u8 * 2, 75, 47, 255]);
            train.push(!(w / 3..w * 2 / 3).contains(&y));
        }
        let axis = Frame::Line([1., 0.]);
        assert!(compatible(&im, &train, axis).is_some());
        for px in im.bgra[4 * w * (w * 2 / 3)..].as_chunks_mut::<4>().0 {
            px[1] = 142;
        }
        assert!(compatible(&im, &train, axis).is_none());
    }
    #[test]
    fn narrow_ink_still_contradicts_a_single_gradient() {
        let w = 48;
        let mut im = OwnedImage { width: w, height: w, bgra: Vec::new() };
        for i in 0..w * w {
            let stripe = i / w == w / 2;
            im.bgra.extend([16 + (i % w) as u8 * 2, if stripe { 223 } else { 75 }, 47, 255]);
        }
        let training = vec![true; w * w];
        let axis = Frame::Line([1., 0.]);
        assert!(compatible(&im, &training, axis).is_none());
    }

    #[test]
    fn a_hard_edge_can_interrupt_a_measured_shade() {
        let w = 64;
        let field = |cut| super::super::spectrum::Field {
            palette: (0..256).map(|t| [t as f64; 3]).collect(),
            tone: (0..w * w).map(|i| (i % w) as f64 + if i % w < cut { 20. } else { 110. }).collect(),
            coverage: vec![1.; w * w],
        };
        let cancel = AtomicBool::new(false);
        // Equal votes on opposite sides support neither as the base coat.
        assert!(underpaint(&field(32), w, &cancel).is_none());
        let f = field(48);
        let (ramp, values, tint) = underpaint(&f, w, &cancel).expect("exposed slope");
        assert_eq!(ramp.stops.len(), 2);
        for x in 2..46 {
            assert!((values[x] - f.tone[x]).abs() <= 0.5);
        }
        // The extra pigment, not an interpolated stop, supplies the edge.
        assert!(tint[48] > 0.);
        for x in [47, 48] {
            let paint = values[x] + tint[x] * (255. - values[x]);
            assert!((paint - f.tone[x]).abs() <= BEND, "{x} {paint}");
        }
    }
    #[test]
    fn an_isolated_blend_is_not_the_edge_of_another_paint() {
        let w = 64;
        let mut im = OwnedImage { width: w, height: w, bgra: Vec::new() };
        for i in 0..w * w {
            let (x, y) = (i % w, i / w);
            let a = 20 + x;
            let b = 216 - y;
            let tone = if x >= 48 {
                b
            } else if y == 24 && (6..38).contains(&x) {
                (3 * a + b) / 4
            } else {
                a
            };
            im.bgra.extend([tone as u8, tone as u8, tone as u8, 255]);
        }
        assert!(adjoining(&im, &AtomicBool::new(false)).is_none());
    }

    #[test]
    fn rounded_stop_colors_keep_the_observed_slope() {
        let fit: Vec<_> = (0..32).map(|i| Sample { p: [i as f64, 0.], c: [20.25 + 2. * i as f64; 3] }).collect();
        let profile = Profile::estimate(&fit, Frame::Line([1., 0.]), vec![0., 32.]).unwrap();
        let gradient = profile.export(&fit, 0., 32.).unwrap();
        let Axis::Linear([[x0, _], [x1, _]]) = gradient.axis else { unreachable!() };
        // Rounding down one quarter of a color level moves both endpoints
        // by one eighth of a pixel on a two-levels-per-pixel ramp.
        let steps = [x0, x1].map(|x| (x * crate::curve_coverage::PATH_UNITS).round() as i64);
        assert_eq!(steps, [-2, 510]);
    }
    #[test]
    fn taper_crossing_grid_vertices_is_one_print() {
        let w = 64;
        for transpose in [false, true] {
            let mut im = OwnedImage { width: w, height: w, bgra: Vec::new() };
            for i in 0..w * w {
                let (x, y) = if transpose { (i / w, i % w) } else { (i % w, i / w) };
                // The center passes through a grid vertex every other column.
                // Integrate the part of the cell below each side of the taper.
                let side = |sign: f64| {
                    let at = |x: usize| {
                        let t = (x as f64 - 8.) / 32.;
                        8. + 16. * t + sign * (1. - t) - y as f64
                    };
                    let area = |v: f64| (v - 1.).max(0.) + v.clamp(0., 1.).powi(2) / 2.;
                    let (l, r) = (at(x), at(x + 1));
                    (area(r) - area(l)) / (r - l)
                };
                let t = if x >= 48 {
                    1.
                } else if (8..40).contains(&x) {
                    side(1.) - side(-1.)
                } else {
                    0.
                };
                let a = 20. + x as f64;
                let b = 216. - y as f64;
                let v = (a + t * (b - a)).round() as u8;
                im.bgra.extend([v, v, v, 255]);
            }
            let scene = adjoining(&im, &AtomicBool::new(false)).expect("one continuous taper");
            assert_eq!(scene.len(), 3);
            let ring = &scene[2].rings[0];
            assert_eq!(ring.len(), 3);
            let q = crate::curve_coverage::PATH_UNITS;
            let [x, y] = if transpose { [24., 40.] } else { [40., 24.] };
            assert!(
                ring.iter().any(|p| (p[4] as f64 / q - x).abs() < 0.5 && (p[5] as f64 / q - y).abs() < 0.5),
                "{ring:?}"
            );
        }
    }

    #[test]
    fn corner_contact_does_not_close_a_cut_or_shift_the_next_line() {
        let w = 96;
        for (inset, offset, radius) in [(0.5, 0., 0.125), (0., 0.5, 0.5)] {
            let mut im = OwnedImage { width: w, height: w, bgra: Vec::new() };
            for i in 0..w * w {
                let (x, y) = (i % w, i / w);
                let side = if x < 32 { -1. } else { 1. };
                let section = |sign: f64| {
                    let shift = side * offset + sign * radius;
                    let coord = |x: usize| {
                        let t = x as f64 - 32.;
                        42. + (t.abs().max(inset) * side) / 4. + shift - y as f64
                    };
                    let sum = |v: f64| (v - 1.).max(0.) + v.clamp(0., 1.).powi(2) * 0.5;
                    (sum(coord(x + 1)) - sum(coord(x))) * 4.
                };
                let a = 24. + x as f64;
                let b = 220. - y as f64;
                let t = if x >= 64 {
                    1.
                } else if (8..56).contains(&x) {
                    section(1.) - section(-1.)
                } else {
                    0.
                };
                let v = (a + t * (b - a)).round() as u8;
                im.bgra.extend([v, v, v, 255]);
            }
            let scene =
                adjoining(&im, &AtomicBool::new(false)).unwrap_or_else(|| panic!("two distinct cuts {inset} {offset}"));
            assert_eq!(scene.len(), 4);
            let mut limits = scene[2..]
                .iter()
                .map(|mark| {
                    let x = mark.rings[0].iter().map(|q| q[4]);
                    let lo = x.clone().min().unwrap();
                    (lo, x.max().unwrap())
                })
                .collect::<Vec<_>>();
            limits.sort();
            assert!(
                limits[1].0 - limits[0].1 >= (2. * inset * crate::curve_coverage::PATH_UNITS) as i64 - 1,
                "{limits:?}"
            );
        }
    }

    #[test]
    fn cut_end_preserves_the_measured_incline() {
        let w = 96;
        for flip in [false, true] {
            let mut im = OwnedImage { width: w, height: w, bgra: Vec::new() };
            for i in 0..w * w {
                let (x, y) = if flip { (i / w, i % w) } else { (i % w, i / w) };
                let lo = (y as f64).max(41.25);
                let hi = (y as f64 + 1.).min(43.75);
                // The right end moves by two columns across the height of the strip.
                let mass = if lo < hi && x >= 8 {
                    let through = |y: f64| {
                        let t = (54. - x as f64) + (y - 41.25) * 0.8;
                        ((t - 1.).max(0.) + 0.5 * t.clamp(0., 1.).powi(2)) / 0.8
                    };
                    through(hi) - through(lo)
                } else {
                    0.
                };
                let v = (24. + y as f64 + if x >= 64 { 128. } else { 96. * mass }).round() as u8;
                im.bgra.extend([v, v, v, 255]);
            }
            let scene = adjoining(&im, &AtomicBool::new(false)).unwrap();
            assert_eq!(scene.len(), 3);
            let ring = &scene[2].rings[0];
            for (x, y) in [(54., 41.25), (56., 43.75)] {
                let q = crate::curve_coverage::PATH_UNITS;
                let axis = usize::from(flip);
                assert!(
                    ring.iter().any(|point| (point[4 + axis] as f64 - x * q).abs() <= 1.
                        && (point[5 - axis] as f64 - y * q).abs() <= 1.),
                    "{ring:?}"
                );
            }
        }
    }

    #[test]
    fn observing_bare_flanks_does_not_rotate_the_measurement() {
        let w = 96;
        for flip in [false, true] {
            let mut im = OwnedImage { width: w, height: w, bgra: Vec::new() };
            for i in 0..w * w {
                let (x, y) = if flip { (i / w, i % w) } else { (i % w, i / w) };
                let edge = |side: f64| {
                    let through = |j: usize| {
                        let t = 24. + (j as f64 - 8.) * 7. / 8. + side / 2. - y as f64;
                        ((t - 1.).max(0.) + 0.5 * t.clamp(0., 1.).powi(2)) * 8. / 7.
                    };
                    through(x + 1) - through(x)
                };
                let v = (24.
                    + y as f64
                    + if x >= 64 {
                        128.
                    } else if (8..24).contains(&x) {
                        96. * (edge(1.) - edge(-1.))
                    } else {
                        0.
                    })
                .round() as u8;
                im.bgra.extend([v, v, v, 255]);
            }
            let scene = adjoining(&im, &AtomicBool::new(false)).unwrap_or_else(|| panic!("rotated {flip}"));
            assert_eq!(scene.len(), 3);
            let ring = &scene[2].rings[0];
            assert_eq!(ring.len(), 4, "{flip} {ring:?}");
            for x in [8., 24.] {
                assert!(
                    ring.iter()
                        .any(|point| (point[4 + usize::from(flip)] as f64 / crate::curve_coverage::PATH_UNITS - x)
                            .abs()
                            <= 0.5),
                    "{ring:?}"
                );
            }
        }
    }

    #[test]
    fn a_gap_can_have_strong_ink_on_both_shared_edges() {
        let w = 96;
        for flip in [false, true] {
            for gap in [0., 0.25, 0.5] {
                let mut im = OwnedImage { width: w, height: w, bgra: Vec::new() };
                for i in 0..w * w {
                    let (x, y) = if flip { (i / w, i % w) } else { (i % w, i / w) };
                    let side = if x < 32 { -1. } else { 1. };
                    let area = |k: f64| {
                        let at = |j: usize| {
                            let s = (j as f64 - 32.).abs().max(gap / 2.) * side;
                            let z = 40. + 0.25 * s + k / 2. - y as f64;
                            ((z - 1.).max(0.) + z.clamp(0., 1.).powi(2) * 0.5) * 4.
                        };
                        at(x + 1) - at(x)
                    };
                    let level = if x >= 64 {
                        128.
                    } else if (8..56).contains(&x) {
                        96. * (area(1.) - area(-1.))
                    } else {
                        0.
                    };
                    let v = (24. + y as f64 + level).round() as u8;
                    im.bgra.extend([v, v, v, 255]);
                }
                let scene = adjoining(&im, &AtomicBool::new(false)).unwrap_or_else(|| panic!("no stroke {gap} {flip}"));
                assert_eq!(scene.len(), if gap == 0. { 3 } else { 4 }, "{gap} {flip}");
                if gap > 0. {
                    let at = (32. * crate::curve_coverage::PATH_UNITS) as i64;
                    let mut spans = scene[2..]
                        .iter()
                        .map(|m| {
                            let x = m.rings[0].iter().map(|q| q[4 + usize::from(flip)]);
                            (x.clone().min().unwrap(), x.max().unwrap())
                        })
                        .collect::<Vec<_>>();
                    spans.sort();
                    assert!(spans[0].1 < at && spans[1].0 > at, "{gap} {flip} {spans:?}");
                }
            }
        }
    }

    #[test]
    fn separate_measured_ends_are_not_joined_at_a_diagonal() {
        let w = 96;
        for inset in [0., 1. / 16.] {
            let mut im = OwnedImage { width: w, height: w, bgra: Vec::new() };
            for i in 0..w * w {
                let (x, y) = (i % w, i / w);
                let side = if x < 32 { -1. } else { 1. };
                let section = |sign: f64| {
                    let coord = |x: usize| {
                        let t = x as f64 - 32.;
                        42. + (t.abs().max(inset) * side) * 2. / 3. + sign / 4. - y as f64
                    };
                    let sum = |v: f64| (v - 1.).max(0.) + v.clamp(0., 1.).powi(2) * 0.5;
                    (sum(coord(x + 1)) - sum(coord(x))) * 1.5
                };
                let ink = if x >= 64 {
                    128.
                } else if (8..56).contains(&x) {
                    96. * (section(1.) - section(-1.))
                } else {
                    0.
                };
                let v = (24. + y as f64 + ink).round() as u8;
                im.bgra.extend([v, v, v, 255]);
            }
            let scene = adjoining(&im, &AtomicBool::new(false)).unwrap();
            assert_eq!(scene.len(), if inset == 0. { 3 } else { 4 }, "cut at {inset}");
            if inset > 0. {
                let left = &scene[2].rings[0];
                let right = &scene[3].rings[0];
                let at = (32. * crate::curve_coverage::PATH_UNITS) as i64;
                assert!(left.iter().all(|q| q[4] < at) && right.iter().all(|q| q[4] > at));
            }
        }
    }

    fn sampled_stripe(slope: f64, width: f64) -> OwnedImage {
        // Four scanlines per pixel, with exact horizontal coverage on
        // each. The same straight edge gives different samples by phase.
        let w = 96;
        let mut im = OwnedImage { width: w, height: w, bgra: Vec::new() };
        for y in 0..w {
            for x in 0..w {
                let mut area = 0.;
                for r in 0..4 {
                    let dy = y as f64 + (r as f64 + 0.5) / 4. - 24.;
                    let l = 8. + (dy - width / 2.) / slope;
                    let h = 8. + (dy + width / 2.) / slope;
                    area += ((x as f64 + 1.).min(h) - (x as f64).max(l)).max(0.) / 4.;
                }
                let ink = if x >= 64 {
                    128.
                } else if (8..56).contains(&x) {
                    96. * area
                } else {
                    0.
                };
                let v = (24. + y as f64 + ink).round() as u8;
                im.bgra.extend([v, v, v, 255]);
            }
        }
        im
    }

    #[test]
    fn scanline_phase_alone_does_not_cut_a_thin_stripe() {
        let scene = adjoining(&sampled_stripe(1. / 7., 0.4), &AtomicBool::new(false)).unwrap();
        assert_eq!(scene.len(), 3);
        let ring = &scene[2].rings[0];
        let unit = crate::curve_coverage::PATH_UNITS;
        for x in [8., 56.] {
            assert_eq!(ring.iter().filter(|q| (q[4] as f64 / unit - x).abs() < 0.5).count(), 2);
        }
    }

    #[test]
    fn a_bare_flank_outside_the_window_is_still_background() {
        let scene = adjoining(&sampled_stripe(4. / 7., 4.), &AtomicBool::new(false)).unwrap();
        assert_eq!(scene.len(), 3);
        let ring = &scene[2].rings[0];
        let (lo, hi) = (ring[2][5], ring[3][5]);
        assert_eq!((lo - hi).unsigned_abs(), (4. * crate::curve_coverage::PATH_UNITS) as u64);
    }

    #[test]
    fn a_straight_print_has_straight_sides_on_the_path_grid() {
        for slope in [1. / 7., 4. / 7.] {
            let scene = adjoining(&sampled_stripe(slope, 0.4), &AtomicBool::new(false)).unwrap();
            assert_eq!(scene.len(), 3);
            let ring = &scene[2].rings[0];
            assert_eq!(ring.len(), 4);
            for j in [0, 2] {
                let [_, _, _, _, x, y] = ring[(j + 3) % 4];
                let [a, b, c, d, u, v] = ring[j];
                assert!(u.abs_diff(x) > (40. * crate::curve_coverage::PATH_UNITS) as u64);
                for (p, q) in [(a, b), (c, d)] {
                    assert_eq!((p - x) * (v - y), (q - y) * (u - x));
                }
            }
        }
    }

    #[test]
    fn inclined_transparent_mark_is_not_a_row_of_patches() {
        let w = 64;
        for vertical in [true, false] {
            let mut im = OwnedImage { width: w, height: w, bgra: Vec::new() };
            for i in 0..w * w {
                let (x, y) = if vertical { (i / w, i % w) } else { (i % w, i / w) };
                let a = 20. + x as f64;
                let b = 216. - y as f64;
                // A vertical width of one pixel at slope 1/4. The edges
                // meet grid lines only at cell borders, so each fraction
                // equals the length at the center of the column.
                let center = 28.5 + (x as f64 + 0.5 - 8.) / 4.;
                let t = if x >= 48 {
                    1.
                } else if (8..40).contains(&x) {
                    (1. - (y as f64 + 0.5 - center).abs()).max(0.) / 4.
                } else {
                    0.
                };
                let c = (a + t * (b - a)).round() as u8;
                im.bgra.extend([c, c, c, 255]);
            }
            let scene = adjoining(&im, &AtomicBool::new(false)).expect("independent measurements of width and opacity");
            assert_eq!(scene.len(), 3);
            let mark = &scene[2];
            let ShadePaint::Gradient(paint) = &mark.paint else { panic!("carry the measured gradient") };
            assert!(
                paint.stops.iter().all(|(_, v)| v[3].abs_diff(64) <= 255 / crate::curve_coverage::PATH_UNITS as u8)
            );
            let ink = contour::coverage(&mark.rings, w, w);
            for x in 9..39 {
                let mut area = 0.;
                for y in 0..w {
                    area += ink[if vertical { x * w + y } else { y * w + x }];
                }
                // The stored ring swaps the two axes for a vertical mark.
                // This reverses the signed integral, not the coated area.
                let orientation = if vertical { -1. } else { 1. };
                assert!((area - orientation).abs() <= 1. / crate::curve_coverage::PATH_UNITS);
            }
        }
    }

    fn marked_paper(w: usize, ink: impl Fn(usize, usize) -> usize) -> Vec<Shade> {
        let mut im = OwnedImage { width: w, height: w, bgra: Vec::new() };
        for i in 0..w * w {
            let (x, y) = (i % w, i / w);
            let back = 225. - y as f64;
            let ink = 25. + ink(x, y) as f64;
            // The stroke separates the bright paper into two interiors.
            // At a shallow incline some samples reach the other pigment,
            // although neither side of the mark belongs to that surface.
            let center = 23.5 + (x as f64 + 0.5) / 32.;
            let t = if x >= 40 {
                1.
            } else if x < 38 {
                (1. - (y as f64 + 0.5 - center).abs()).max(0.)
            } else {
                0.
            };
            let v = (back + t * (ink - back)).round() as u8;
            im.bgra.extend([v, v, v, 255]);
        }
        let scene = adjoining(&im, &AtomicBool::new(false)).expect("the same slopes on both sides of the line");
        assert_eq!(scene.len(), 3);
        scene
    }

    #[test]
    fn one_opaque_mark_can_interrupt_a_continuous_shade() {
        let w = 72;
        let scene = marked_paper(w, |_, y| y);
        assert_eq!(scene[2].rings[0].len(), 4);
        let ShadePaint::Gradient(paper) = &scene[1].paint else { panic!("missing paper") };
        for y in 0..w {
            assert!(paper.at(10.5, y as f64 + 0.5)[0].abs_diff((225 - y) as u8) <= 1);
        }
        let covered = contour::coverage(&scene[2].rings, w, w);
        for x in 1..37 {
            let area = covered[x..].iter().step_by(w).sum::<f64>();
            assert!((area - 1.).abs() <= 1. / crate::curve_coverage::PATH_UNITS);
        }
    }

    #[test]
    fn taper_measures_whether_the_printed_ramp_continues() {
        let w = 96;
        for start in [0, 64] {
            let mut im = OwnedImage { width: w, height: w, bgra: Vec::new() };
            for i in 0..w * w {
                let (x, y) = (i % w, i / w);
                let side = |sign: f64| {
                    let at = |u: usize| {
                        let t = (u as f64 - 8.) / 48.;
                        50. - 18. * t + sign * 1.25 * (1. - t) - y as f64
                    };
                    let area = |v: f64| (v - 1.).max(0.) + v.clamp(0., 1.).powi(2) * 0.5;
                    let (l, r) = (at(x), at(x + 1));
                    (area(r) - area(l)) / (r - l)
                };
                let a = 24. + y as f64;
                let b = 160. + x.max(start) as f64 / 2.;
                let t = if x >= 64 {
                    1.
                } else if (8..56).contains(&x) {
                    side(1.) - side(-1.)
                } else {
                    0.
                };
                let v = (a + t * (b - a)).round() as u8;
                im.bgra.extend([v, v, v, 255]);
            }
            let scene = adjoining(&im, &AtomicBool::new(false)).expect("one continuous taper");
            assert_eq!(scene.len(), 3);
            let ink = &scene[2];
            let ShadePaint::Gradient(paint) = &ink.paint else { panic!("missing mark") };
            let start_color = paint.at(8.5, 50.)[0];
            assert!(start_color.abs_diff(160 + 8.max(start) as u8 / 2) <= 1, "stop {start} received {start_color}");
            assert_eq!(ink.rings[0].len(), 3, "stop {start}");
        }
    }

    #[test]
    fn carry_a_slope_only_as_far_as_the_ink_requires() {
        // The large, solid panel on the right is the same in both
        // drawings. Only the detached line shows where the ramp starts.
        for start in [0, 40] {
            let scene = marked_paper(72, |x, _| x.max(start));
            let ShadePaint::Gradient(paint) = &scene[2].paint else { panic!("missing line") };
            for x in 0..38 {
                assert!(paint.at(x as f64 + 0.5, 23.5)[0].abs_diff(25 + x.max(start) as u8) <= 1);
            }
        }
    }

    #[test]
    fn a_reversal_in_light_is_not_ink_leaking_across_a_straight_edge() {
        let w = 64;
        let mut im = OwnedImage { width: w, height: w, bgra: Vec::new() };
        for i in 0..w * w {
            let (x, y) = (i % w, i / w);
            // The first ramp changes direction in its last two columns.
            // Every pixel still belongs entirely to one sheet.
            let v = if x < 40 { 168 - 4 * x.abs_diff(37) } else { 32 + y };
            im.bgra.extend([v as u8, v as u8, v as u8, 255]);
        }
        if let Some(scene) = adjoining(&im, &AtomicBool::new(false)) {
            let ink = contour::coverage(&scene[1].rings, w, w);
            for (i, t) in ink.into_iter().enumerate() {
                let expected = f64::from(i % w >= 40);
                assert!((t - expected).abs() <= 1. / crate::curve_coverage::PATH_UNITS, "at {i}, {t}");
            }
        }
    }

    #[test]
    fn faint_end_is_not_a_pure_sample() {
        let w = 64;
        let mut im = OwnedImage { width: w, height: w, bgra: Vec::new() };
        for i in 0..w * w {
            let (x, y) = (i % w, i / w);
            let paper = 130. + x as f64;
            let dye = 40. + y as f64;
            let area = if x >= 40 {
                1.
            } else if (7..35).contains(&x) {
                // A vertical width of one, ending at x=7.25. At the
                // terminal column the signal is shared by two pixels.
                let a = 7.25f64.max(x as f64);
                let b = x as f64 + 1.;
                let center = 28. - ((a + b) / 2. - 7.5) / 4.;
                0.25 * (b - a) * (1. - (y as f64 + 0.5 - center).abs()).max(0.)
            } else {
                0.
            };
            let v = (paper + area * (dye - paper)).round() as u8;
            im.bgra.extend([v, v, v, 255]);
        }
        let scene = adjoining(&im, &AtomicBool::new(false)).expect("retain a faint terminal");
        assert_eq!(scene.len(), 3);
        let ShadePaint::Gradient(paint) = &scene[2].paint else { panic!("missing line") };
        assert!(paint.stops.iter().all(|(_, v)| v[3].abs_diff(64) <= 255 / crate::curve_coverage::PATH_UNITS as u8));
        let covered = contour::coverage(&scene[2].rings, w, w);
        let tip = covered[7..].iter().step_by(w).sum::<f64>();
        assert!((tip - 0.75).abs() <= 1. / crate::curve_coverage::PATH_UNITS, "{tip}");
    }
}
