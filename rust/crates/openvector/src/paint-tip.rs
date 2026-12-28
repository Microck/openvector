//! Recover tips narrower than one cell by integrating both sides together.
use super::{Pt, Samples, dist, linear_opening, mix, solve, sub};
#[derive(Clone, Copy, Debug)]
struct Stripe {
    origin: f64,
    axis: usize,
    dir: f64,
    depth: f64,
    a: [f64; 6],
    root: f64,
    spread: f64,
    loss: f64,
}
impl Stripe {
    fn at(&self, z: f64, side: usize) -> f64 {
        let p = &self.a[3 * side..];
        p[0] + z * (p[1] + z * p[2])
    }
    fn along(&self, p: Pt) -> f64 {
        (p[self.axis] - self.origin) * self.dir
    }
    fn pos(&self, z: f64, side: usize) -> Pt {
        let mut p = [0.; 2];
        p[self.axis] = self.origin + z * self.dir;
        p[1 - self.axis] = self.at(z, side);
        p
    }
    fn covers(&self, p: Pt) -> bool {
        let z = self.along(p);
        if z < -0.5 || z > self.depth {
            return false;
        }
        let v = p[1 - self.axis];
        self.at(z, 0) - 1. <= v && v <= self.at(z, 1) + 1.
    }
}
#[derive(Clone, Copy)]
struct Span {
    lo: usize,
    end: usize,
    width: f64,
    center: f64,
}
// Three samples determine the quadratic, in addition to the unresolved
// end and an independent observation.
const MIN_ROWS: usize = 5;

fn stripe_fit(mut strip: Stripe, rows: &[Span], read: impl Fn(usize, usize) -> f64) -> Option<Stripe> {
    // A row narrower than a pixel need not contain any covered center.
    // The total ink is still the projected distance between the two rails.
    let mut gram = [[0.; 3]; 3];
    let mut target = [[0.; 3]; 2];
    for (i, s) in rows.iter().enumerate() {
        let t = i as f64 + 0.5;
        let v = [1., t, t * t];
        for j in 0..3 {
            for k in 0..3 {
                gram[j][k] += s.width * v[j] * v[k];
            }
            for (p, sgn) in target.iter_mut().zip([-0.5, 0.5]) {
                p[j] += s.width * v[j] * (s.center + sgn * s.width);
            }
        }
    }
    for (flank, rhs) in strip.a.as_chunks_mut::<3>().0.iter_mut().zip(target) {
        *flank = solve(gram, rhs)?;
    }
    // Integrate the interval back into each pixel. Clipped length changes
    // only in the cells containing its left and right endpoints.
    const S: usize = super::PATH_UNITS as usize;
    let evaluate = |s: &Stripe| {
        let mut mat = [[0.; 7]; 7];
        let mut rhs = [0.; 7];
        let mut loss = 0.;
        let mut scan = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            scan.clear();
            for j in 0..row.end - row.lo + 4 {
                let x = row.lo as f64 + j as f64 - 2.;
                let mut value = 0.;
                let mut v = [0.; 6];
                for k in 0..S {
                    let t = i as f64 + (k as f64 + 0.5) / S as f64;
                    let a = s.at(t, 0) - x;
                    let b = s.at(t, 1) - x;
                    if b <= a {
                        continue;
                    }
                    value += (b.min(1.) - a.max(0.)).max(0.);
                    for (o, edge, d) in [(0, a, -1.), (3, b, 1.)] {
                        if edge > 0. && edge < 1. {
                            v[o] += d;
                            v[o + 1] += t * d;
                            v[o + 2] += t * t * d;
                        }
                    }
                }
                scan.push((value, v));
            }
            // Fit a single transverse spread to the interval. Each
            // neighbor receives the same fraction of a cell's ink, so
            // this term cannot alter the integrated width of any row.
            for (j, pixels) in (row.lo - 1..).zip(scan.windows(3)) {
                let [(left, l), (center, c), (right, r)] = *pixels else { unreachable!() };
                let spread = left + right - 2. * center;
                let err = read(i, j) * S as f64 - center - s.spread * spread;
                let v: [f64; 7] =
                    std::array::from_fn(|k| if k == 6 { spread } else { c[k] + s.spread * (l[k] + r[k] - 2. * c[k]) });
                loss += err * err;
                for u in 0..7 {
                    rhs[u] += v[u] * err;
                    for k in 0..7 {
                        mat[u][k] += v[u] * v[k];
                    }
                }
            }
        }
        (loss / (S * S) as f64, mat, rhs)
    };
    let (mut loss, mut mat, mut rhs) = evaluate(&strip);
    for _ in 0..f64::MANTISSA_DIGITS {
        let Some(delta) = solve(mat, rhs) else { break };
        let mut step = 1.;
        loop {
            let mut probe = strip;
            for (v, d) in probe.a.iter_mut().zip(delta) {
                *v += step * d;
            }
            probe.spread = (strip.spread + step * delta[6]).clamp(0., 0.5);
            let (new, m, r) = evaluate(&probe);
            if new < loss {
                strip = probe;
                (loss, mat, rhs) = (new, m, r);
                break;
            }
            step *= 0.5;
            if step <= f64::EPSILON.sqrt() {
                break;
            }
        }
        if step <= f64::EPSILON.sqrt() || delta.iter().all(|v| v.abs() * step <= f64::EPSILON.sqrt()) {
            break;
        }
    }
    if loss > 0.25 {
        return None;
    }
    let [l, u, a, r, v, b] = strip.a;
    let disc = (v - u) * (v - u) - 4. * (b - a) * (r - l);
    if disc <= 0. {
        return None;
    }
    let z = -2. * (r - l) / (v - u + disc.sqrt());
    // Two rounded grid positions can hide one unit of width. A filter may
    // spread that much area beyond a genuine tip. Such rows cannot count
    // as observations of either side of the taper.
    let before = z as usize;
    if z < -1.
        || before > rows.len() - MIN_ROWS
        || rows[..before].iter().map(|r| r.width).sum::<f64>() > 1. / super::PATH_UNITS
    {
        return None;
    }
    let open = &rows[before + 1..];
    if !linear_opening(open.len(), |i| (i as f64, open[i].width)) {
        return None;
    }

    // A fitted interval can miss the observed run entirely. Check its
    // full projected width as well as the loss on the observed cells.
    for (i, row) in rows.iter().enumerate() {
        let width = (0..S)
            .map(|k| {
                let t = i as f64 + (k as f64 + 0.5) / S as f64;
                (strip.at(t, 1) - strip.at(t, 0)).max(0.)
            })
            .sum::<f64>()
            / S as f64;
        if (width - row.width).abs() > 0.5 {
            return None;
        }
    }
    let slopes = [u + 2. * a * z, v + 2. * b * z];
    if 1. + slopes[0] * slopes[1] <= 0. || (slopes[0] + slopes[1]).abs() > 2. {
        return None;
    }
    if strip.at(strip.depth, 0) >= strip.at(strip.depth, 1) {
        return None;
    }
    strip.root = z;
    strip.loss = loss;
    Some(strip)
}
fn stripes(data: &[f64], w: usize, h: usize) -> Vec<Stripe> {
    let mut all = Vec::new();
    for axis in 0..2 {
        let (length, breadth, along, across) = if axis == 0 { (w, h, 1, w) } else { (h, w, w, 1) };
        for light in [true, false] {
            for dir in [1., -1.] {
                let read = |i: usize, j: usize| {
                    let p = data[(if dir > 0. { i } else { length - 1 - i }) * along + j * across];
                    if light { p } else { 1. - p }
                };
                for i in 1..length {
                    let mut j = 1;
                    while j + 1 < breadth {
                        if read(i, j) == 0. || read(i, j - 1) > 0. {
                            j += 1;
                            continue;
                        }
                        let first = j;
                        while j < breadth && read(i, j) > 0. {
                            j += 1;
                        }
                        if j >= breadth || (first - 1..=j).any(|k| read(i - 1, k) > 0.) {
                            continue;
                        }
                        let mut rows: Vec<Span> = Vec::new();
                        let (mut lo, mut end) = (first, j);
                        for y in i..length {
                            if y > i {
                                let Some(seed) = (lo - 1..=end).find(|&k| read(y, k) > 0.) else {
                                    break;
                                };
                                let old = end;
                                lo = seed;
                                while lo > 0 && read(y, lo - 1) > 0. {
                                    lo -= 1;
                                }
                                end = seed + 1;
                                while end < breadth && read(y, end) > 0. {
                                    end += 1;
                                }
                                if lo == 0 || end == breadth || (end..=old).any(|k| read(y, k) > 0.) {
                                    break;
                                }
                            }
                            let (mut width, mut moment) = (0., 0.);
                            for k in lo..end {
                                let p = read(y, k);
                                width += p;
                                moment += p * (k as f64 + 0.5);
                            }
                            let a = read(y, lo);
                            let b = read(y, end - 1);
                            let center = (moment + 0.5 * (a * (1. - a) - b * (1. - b))) / width;
                            if rows.is_empty() && width >= 1. {
                                break;
                            }
                            if let Some(first) = rows.first()
                                && (center - first.center).abs() > rows.len() as f64 + 1.
                            {
                                break;
                            }
                            let resolved = width >= 2. && rows.last().is_some_and(|s| s.width >= 2.);
                            rows.push(Span { lo, end, width, center });
                            if !resolved {
                                continue;
                            }
                            if rows.len() >= MIN_ROWS {
                                let init = Stripe {
                                    a: [0.; 6],
                                    origin: if dir > 0. { i as f64 } else { (length - i) as f64 },
                                    axis,
                                    dir,
                                    depth: rows.len() as f64 - 0.5,
                                    root: 0.,
                                    spread: 0.,
                                    loss: 0.,
                                };
                                if let Some(s) = stripe_fit(init, &rows, |k, t| read(i + k, t)) {
                                    let p = s.pos(s.root, 0);
                                    if p[0] > 0. && p[0] < w as f64 && p[1] > 0. && p[1] < h as f64 {
                                        all.push(s);
                                    }
                                }
                            }
                            break;
                        }
                    }
                }
            }
        }
    }
    all.sort_by(|a, b| a.loss.total_cmp(&b.loss));
    all
}
fn insert_cap(s: Stripe, path: &mut Samples) -> bool {
    let Samples { p, sharp, original } = path;
    let n = p.len();
    let z = s.depth;
    let tip = s.pos(s.root, 0);
    for a in 0..n {
        if s.along(p[a]) < z || s.along(p[(a + 1) % n]) >= z {
            continue;
        }
        let mut b = a + 1;
        while b < a + n && s.along(p[b % n]) < z {
            b += 1;
        }
        if b == a + n {
            continue;
        }
        let end = b % n;
        let section = |u: Pt, v: Pt| mix(u, v, (z - s.along(u)) / (s.along(v) - s.along(u)));
        let qa = section(p[a], p[(a + 1) % n]);
        let qb = section(p[end], p[(b - 1) % n]);
        let side = usize::from(qa[1 - s.axis] > qb[1 - s.axis]);
        if dist(qa, s.pos(z, side)) > 0.5 || dist(qb, s.pos(z, 1 - side)) > 0.5 {
            continue;
        }
        if (a + 1..b).any(|k| !s.covers(p[k % n])) {
            continue;
        }
        if (a + 1..b).any(|k| sharp[k % n] && dist(p[k % n], tip) < 0.5) {
            continue;
        }
        let mut cap = Vec::new();
        let mut corners = Vec::new();
        for (edge, idx) in [(p[a], side), (p[end], 1 - side)] {
            let end = s.along(edge);
            let steps = (dist(edge, tip) * 2.).ceil() as usize;
            let offset = sub(edge, s.pos(end, idx));
            if idx != side {
                cap.push(tip);
                corners.push(true);
            }
            for j in 1..steps {
                let t = if idx == side { 1. - j as f64 / steps as f64 } else { j as f64 / steps as f64 };
                let mut q = s.pos(s.root + t * (end - s.root), idx);
                for k in 0..2 {
                    q[k] += offset[k] * t * t;
                }
                cap.push(q);
                corners.push(false);
            }
        }
        p.rotate_left(a);
        sharp.rotate_left(a);
        original.rotate_left(a);
        original.splice(1..b - a, cap.iter().copied());
        p.splice(1..b - a, cap);
        sharp.splice(1..b - a, corners);
        return true;
    }
    false
}
pub(super) fn tapertips(paths: &mut Vec<Samples>, data: &[f64], w: usize, h: usize) {
    let mut tips = Vec::new();
    for s in stripes(data, w, h) {
        let tip = s.pos(s.root, 0);
        if tips.iter().any(|&v| dist(tip, v) < 1.) {
            continue;
        }
        if let Some(i) = paths.iter_mut().position(|path| insert_cap(s, path)) {
            tips.push(tip);
            // The same exposed run can produce small disconnected loops at
            // the half-coverage level. The fitted interval now owns that ink.
            for j in (0..paths.len()).rev() {
                if j != i && paths[j].p.iter().all(|&q| s.covers(q)) {
                    paths.remove(j);
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn optical_spread_cannot_turn_a_round_end_into_a_point() {
        let w = 64;
        for radius in [2., 2.5, 3., 3.5, 4.] {
            for dx in [0., 0.25, 0.5, 0.75] {
                let mut field = vec![0.; w * 16];
                for x in 0..w {
                    for sample in 0..16 {
                        let t = (x as f64 + (sample as f64 + 0.5) / 16. - 32. - dx) / 28.;
                        let span = radius * (1. - t * t).max(0.).sqrt();
                        for y in 1..15 {
                            let s = y as f64 - 8.;
                            let covered = ((s + 1.).min(span) - s.max(-span)).max(0.) / 16.;
                            field[w * y + x] += covered * 0.75;
                            field[w * (y - 1) + x] += covered / 8.;
                            field[w * (y + 1) + x] += covered / 8.;
                        }
                    }
                }
                assert!(stripes(&field, w, 16).is_empty(), "ellipse {radius} shifted by {dx}");
                for value in &mut field {
                    *value = (*value * 16.).round() / 16.;
                }
                assert!(stripes(&field, w, 16).is_empty(), "quantized ellipse {radius} shifted by {dx}");
            }
        }
    }
}
