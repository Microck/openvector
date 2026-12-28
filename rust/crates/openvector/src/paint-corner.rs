//! Decide if two measured shoulders share a vertex. Smooth contours can
//! have the same apparent bend, especially at the ends of a narrow oval.
use super::{PATH_UNITS, Pt, add_area, binary, cross, dist, dot, linear_opening, mix, solve, sub, unit};

// Same support as the ray fit. At half-pixel spacing skip the first
// two source pixels blurred by smoothing. Use the next six to estimate
// each arm, retaining its outer half to join the unaffected contour.
const INNER: usize = 4;
const SPAN: usize = 16;
const REACH: usize = (SPAN - INNER) / 2;
const RADIUS: f64 = REACH as f64 / 2.;
const SAMPLES: usize = SPAN - INNER + 1;
// One extra cell on each side for the exposure stencil.
const W: usize = 2 * REACH + 3;
type ArmPair = [Pt; 2 * SPAN + 1];
type Grid = [f64; W * W];
const PARAMETERS: usize = 4;
type Jacobian = [[f64; PARAMETERS]; W * W];
type Cells = [(usize, bool)];

fn point(j: usize, origin: [i32; 2]) -> [i32; 2] {
    [origin[0] + (j % W) as i32, origin[1] + (j / W) as i32]
}
fn neighbors(j: usize) -> [usize; 4] {
    [j - 1, j + 1, j - W, j + W]
}
fn load(j: usize, g: &Grid) -> f64 {
    neighbors(j).iter().map(|&k| g[k]).sum()
}
fn bow(t: f64) -> f64 {
    4. * t * (1. - t)
}

// A replacement and the previous arc in reverse make a closed contour.
// Their signed difference updates only the affected cells, leaving any
// other edges crossing this patch in the prediction.
fn sweep(arc: &[Pt], origin: [i32; 2], sign: f64, mut visit: impl FnMut(usize, usize, Pt, f64, f64)) -> Grid {
    let mut area = [0.; W * W];
    for (i, pair) in arc.windows(2).enumerate() {
        let d = sub(pair[1], pair[0]);
        crate::curve_coverage::visit_cells(pair[0], pair[1], |x, y, mid, f| {
            let y = y - origin[1];
            let x = x - origin[0] as f64;
            if y < 0 || y >= W as i32 || x < 0. {
                return;
            }
            let start = y as usize * W;
            let col = add_area(&mut area[start..start + W], x, sign * f * d[1]);
            if x < W as f64 {
                visit(i, start + col, d, mid, f);
            }
        });
    }
    for row in area.as_chunks_mut::<W>().0 {
        let mut a = 0.;
        for x in row.iter_mut().rev() {
            a += *x;
            *x = a;
        }
    }
    area
}

// Without fractional coverage a pixel records only which side contains
// its center. Fit the supporting lines and check those signs directly.
fn center_samples(old: &ArmPair, data: &[f64], w: usize, h: usize) -> Option<ArmPair> {
    let line = |side: usize| {
        let at = |k: usize| if side == 0 { old[SPAN - k] } else { old[SPAN + k] };
        let mut a = [0.; 2];
        let mut u = [0.; 2];
        for k in INNER..=SPAN {
            let z = at(k);
            for j in 0..2 {
                a[j] += z[j] / SAMPLES as f64;
                u[j] += z[j] * (k as f64 - (SPAN + INNER) as f64 / 2.);
            }
        }
        let u = unit(u);
        (INNER..=SPAN).all(|k| cross(sub(at(k), a), u).abs() <= 0.5).then_some((a, u))
    };
    let (a, u) = line(0)?;
    let (b, v) = line(1)?;
    let det = cross(u, v);
    // Reject intersections that magnify half a cell of uncertainty beyond a pixel.
    if det.abs() < 0.5 {
        return None;
    }
    let t = cross(sub(b, a), v) / det;
    let tip = [a[0] + u[0] * t, a[1] + u[1] * t];
    if dist(tip, old[SPAN]) > RADIUS {
        return None;
    }
    // Check the supporting lines over the entire interval used
    // to estimate them, including the outermost two pixels.
    let radius = SPAN / 2;
    let [x, y] = tip.map(|v| v as usize);
    let mut inside = true;
    let mut outside = true;
    for py in y.saturating_sub(radius)..(y + radius + 1).min(h) {
        for px in x.saturating_sub(radius)..(x + radius + 1).min(w) {
            let r = sub([px as f64 + 0.5, py as f64 + 0.5], tip);
            if dot(r, r) > (radius * radius) as f64 {
                continue;
            }
            let d = (cross(u, r) * det.signum()).min(cross(r, v) * det.signum());
            if d.abs() > 0.25 {
                let agrees = (data[py * w + px] > 0.5) == (d > 0.);
                inside &= agrees;
                outside &= !agrees;
            }
        }
    }
    if !inside && !outside {
        return None;
    }
    let mut q = *old;
    for (side, direction) in [u, v].into_iter().enumerate() {
        let end = old[side * 2 * SPAN];
        let [x, y] = unit(sub(end, old[SPAN]));
        let normal = [-y, x];
        let shift = cross(sub(tip, end), direction) / cross(normal, direction);
        if !shift.is_finite() {
            return None;
        }
        for k in 0..=REACH {
            let t = k as f64 / SPAN as f64;
            let p = mix(tip, end, t);
            q[SPAN - k + 2 * side * k] = [p[0] + normal[0] * (t * shift), p[1] + normal[1] * (t * shift)];
        }
    }
    Some(q)
}

// The same directional transfer as in the contact paint estimate.
// Infer it from the arms outside the central cell diagonal, so a rounded
// corner cannot supply its own evidence for diffusion. At most a quarter
// of the signal can come from each of four neighbors.
fn transfer(a: f64, q: f64) -> Pt {
    [(1. - a) * q, -a * (4. - q)]
}
fn exposure(signal: &Grid, area: &Grid, fixed: &Grid, cells: &Cells) -> Pt {
    let mut gram = [[0.; 2]; 2];
    let mut prod = [0.; 2];
    for &(j, central) in cells {
        if central {
            continue;
        }
        let r = transfer(signal[j], load(j, signal));
        for k in 0..2 {
            prod[k] -= r[k] * (area[j] + fixed[j]);
            for i in 0..2 {
                gram[k][i] += r[k] * r[i];
            }
        }
    }
    // A convex quadratic on a box attains its minimum either at the
    // stationary point or at a one-dimensional minimum on a side.
    let mut rates = [0.; 2];
    let mut best = 0.;
    let mut take = |r: Pt| {
        let gain = 2. * dot(r, prod) - dot(r, gram.map(|v| dot(v, r)));
        if gain > best {
            best = gain;
            rates = r;
        }
    };
    let [[a, b], [_, c]] = gram;
    let det = a * c - b * b;
    if det > 0. {
        let r = [(c * prod[0] - b * prod[1]) / det, (a * prod[1] - b * prod[0]) / det];
        if r.iter().all(|v| (0.0..=0.25).contains(v)) {
            return r;
        }
    }
    for e in [0., 0.25] {
        if c > 0. {
            take([e, ((prod[1] - e * b) / c).clamp(0., 0.25)]);
        }
        if a > 0. {
            take([((prod[0] - e * b) / a).clamp(0., 0.25), e]);
        }
    }
    rates
}

// The signed area cut from the vertex by a circular fillet of radius
// one source pixel. Sample its rational quadratic on the writer grid.
fn fillet(tip: Pt, u: Pt, v: Pt, origin: [i32; 2]) -> Option<Grid> {
    let weight = ((1. - dot(u, v)) * 0.5).sqrt();
    if weight <= 0. || 1. / weight - 1. < 1. / PATH_UNITS {
        return None;
    }
    let length = (1. - weight * weight).max(0.).sqrt() / weight;
    if length > REACH as f64 {
        return None;
    }
    let [l, r] = [u, v].map(|d| mix(tip, [tip[0] + d[0], tip[1] + d[1]], length));
    let mut patch = [tip; SPAN + 3];
    for j in 0..=SPAN {
        let t = j as f64 / SPAN as f64;
        let b = [(1. - t).powi(2), 2. * t * (1. - t) * weight, t * t];
        for k in 0..2 {
            patch[1 + j][k] = (b[0] * l[k] + b[1] * tip[k] + b[2] * r[k]) / (b[0] + b[1] + b[2]);
        }
    }
    Some(sweep(&patch, origin, 1., |_, _, _, _, _| {}))
}

fn propose(old: &ArmPair, data: &[f64], smooth: &[f64], w: usize, h: usize) -> Option<ArmPair> {
    let start = old[SPAN];
    let origin = start.map(|v| v.floor() as i32 - REACH as i32 - 1);
    let mut window = [0.; W * W];
    let mut fixed = sweep(old, origin, -1., |_, _, _, _, _| {});
    let mut cells = Vec::new();
    let mut curved = 0.;
    let mut round = 0.;
    let mut partial = 0;
    for (j, a) in fixed.iter_mut().enumerate() {
        let [x, y] = point(j, origin);
        if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
            continue;
        }
        let k = y as usize * w + x as usize;
        let e = smooth[k] - data[k];
        window[j] = data[k];
        *a += e;
        let v = sub([x as f64 + 0.5, y as f64 + 0.5], start);
        let d2 = dot(v, v);
        if d2 > (REACH * REACH) as f64 {
            continue;
        }
        curved += e * e;
        if d2 <= 2. {
            round += e * e;
        }
        cells.push((j, d2 <= 2.));
        partial += usize::from(data[k] != 0. && data[k] != 1.);
    }
    if partial == 0 {
        return center_samples(old, data, w, h);
    }
    // A clipped pixel constrains the fit but doesn't measure a position.
    // The two coordinates and the two bows need at least one independent
    // residual to distinguish the sharp and rounded models.
    if partial <= PARAMETERS {
        return None;
    }
    let ends = [old[0], old[2 * SPAN]];
    let normals = ends.map(|e| {
        let [x, y] = unit(sub(e, start));
        [-y, x]
    });
    let mut bends: Pt =
        std::array::from_fn(|s| dot(normals[s], sub(old[SPAN / 2 + s * SPAN], mix(start, ends[s], 0.5))));
    let mut tip = start;
    // Keep the four local refinement steps of the ray fit. The unknowns
    // are a shared position and one normal displacement per quadratic.
    for pass in 0..=4 {
        let q: ArmPair = std::array::from_fn(|i| {
            let s = usize::from(i > SPAN);
            let t = i.abs_diff(SPAN) as f64 / SPAN as f64;
            let arm = mix(tip, ends[s], t);
            let d = bow(t) * bends[s];
            [arm[0] + normals[s][0] * d, arm[1] + normals[s][1] * d]
        });
        let mut jac: Jacobian = [[0.; PARAMETERS]; W * W];
        let mut area = sweep(&q, origin, 1., |i, j, d, m, f| {
            // Integral of normal motion along the part inside the cell.
            let side = usize::from(i >= SPAN);
            let a = i.abs_diff(SPAN) as f64 / SPAN as f64;
            let b = (i + 1).abs_diff(SPAN) as f64 / SPAN as f64;
            let r = &mut jac[j];
            let t = 1. - (a * (1. - m) + b * m);
            r[0] += f * d[1] * t;
            r[1] -= f * d[0] * t;
            r[side + 2] += f * cross(normals[side], d) * ((1. - m) * bow(a) + m * bow(b));
        });
        let signal: Grid = std::array::from_fn(|j| (area[j] + fixed[j] + window[j]).clamp(0., 1.));
        let rates = exposure(&signal, &area, &fixed, &cells);
        if rates != [0.; 2] {
            let original = jac;
            for &(j, _) in &cells {
                let q = load(j, &signal);
                area[j] += dot(rates, transfer(signal[j], q));
                let local = 1. - rates[0] * q - rates[1] * (4. - q);
                let tangent = rates[0] * (1. - signal[j]) + rates[1] * signal[j];
                for k in 0..PARAMETERS {
                    let sum = neighbors(j).iter().map(|&l| original[l][k]).sum::<f64>();
                    jac[j][k] = local * original[j][k] + tangent * sum;
                }
            }
        }
        let mut eq = [[0.; PARAMETERS]; PARAMETERS];
        let mut rhs = [0.; PARAMETERS];
        let mut loss = 0.;
        let mut center = 0.;
        for &(j, central) in &cells {
            let e = fixed[j] + area[j];
            loss += e * e;
            if central {
                center += e * e;
            }
            for i in 0..PARAMETERS {
                rhs[i] -= jac[j][i] * e;
                for k in 0..PARAMETERS {
                    eq[i][k] += jac[j][i] * jac[j][k];
                }
            }
        }
        if pass < 4 {
            let step = solve(eq, rhs)?;
            for k in 0..2 {
                tip[k] += step[k];
                bends[k] += step[k + 2];
            }
            if dist(tip, start) >= RADIUS || bends.iter().any(|v| v.abs() >= RADIUS) {
                return None;
            }
            continue;
        }
        // Neither the tip nor the arms can pay for an error in the other.
        // Bound the total residual norm by half a coverage cell.
        if loss - center >= curved - round || center >= round || loss >= 0.5 * 0.5 {
            return None;
        }
        let u = unit(sub(q[SPAN - 1], tip));
        let v = unit(sub(q[SPAN + 1], tip));
        let turn = cross(sub(old[SPAN - REACH], start), sub(old[SPAN + REACH], start));
        if cross(u, v) * turn <= 0. || cross(u, v).abs() < 1. / PATH_UNITS {
            return None;
        }
        let mut soft = fillet(tip, u, v, origin)?;
        if rates != [0.; 2] {
            let original = soft;
            for &(j, _) in &cells {
                let q = load(j, &signal);
                soft[j] +=
                    dot(rates, sub(transfer(signal[j] + original[j], q + load(j, &original)), transfer(signal[j], q)));
            }
        }
        // Compare joins after removing the motion that the four common
        // fit coordinates could explain in either model.
        let mut effect = [0.; PARAMETERS];
        for &(j, _) in &cells {
            for k in 0..PARAMETERS {
                effect[k] += jac[j][k] * soft[j];
            }
        }
        let adjustment = solve(eq, effect)?;
        let mut gain = 0.;
        let mut signal_energy = 0.;
        for &(j, _) in &cells {
            let mut a = soft[j];
            for k in 0..PARAMETERS {
                a -= jac[j][k] * adjustment[k];
            }
            signal_energy += a * a;
            gain += a * (2. * (area[j] + fixed[j]) + a);
        }
        // A rounded and a sharp vertex must be separable in the
        // direction in which their predicted coverages differ. Estimate
        // the residual variance after fitting the coordinates and bows.
        return (gain > 0. && signal_energy * (partial - PARAMETERS) as f64 > loss).then_some(q);
    }
    unreachable!()
}

pub(super) fn corners(p: &mut [Pt], data: &[f64], smooth: &[f64], w: usize, h: usize) -> Vec<bool> {
    let n = p.len();
    let mut sharp = vec![false; n];
    if n < 2 * SPAN {
        return sharp;
    }
    let original = p.to_vec();
    let at = |i: usize, d: isize| original[(i as isize + d).rem_euclid(n as isize) as usize];
    let reach = REACH as isize;
    let bend = |i: usize| 1. + dot(unit(sub(at(i, -reach), at(i, 0))), unit(sub(at(i, reach), at(i, 0))));
    let mut candidates: Vec<_> = (0..n)
        .filter(|&i| {
            let q = at(i, 0);
            if binary(data, w, q[0] as usize, q[1] as usize) {
                return bend(i) > 0.25;
            }
            if bend(i) <= bend((i + n - 1) % n) || bend(i) < bend((i + 1) % n) {
                return false;
            }
            let a = at(i, -reach);
            let b = at(i, reach);
            cross(sub(q, a), sub(b, a)).abs() > dist(a, b) / PATH_UNITS
        })
        .collect();
    candidates.sort_by(|&a, &b| bend(b).total_cmp(&bend(a)));
    'next: for i in candidates {
        if (i + n - 2 * REACH..=i + n + 2 * REACH).any(|j| sharp[j % n]) {
            continue;
        }
        let old = std::array::from_fn(|k| at(i, k as isize - SPAN as isize));
        let Some(q) = propose(&old, data, smooth, w, h) else { continue };

        let tip = q[SPAN];
        let u = unit(sub(q[SPAN - 1], tip));
        let v = unit(sub(q[SPAN + 1], tip));
        let axis = unit([u[0] + v[0], u[1] + v[1]]);
        if !linear_opening(SAMPLES, |i| {
            let k = i + INNER;
            let (l, r) = (old[SPAN - k], old[SPAN + k]);
            (dot(mix(l, r, 0.5), axis), cross(axis, sub(l, r)).abs())
        }) {
            continue;
        }
        // Retain the order of the edge samples on both sides of the splice.
        for sign in [-1, 1] {
            let at = |k: usize| (SPAN as isize + sign * k as isize) as usize;
            let end = q[at(REACH)];
            let join = old[at(REACH + 1)];
            let d = sub(join, end);
            if dot(sub(end, q[at(REACH - 1)]), d) <= 0. || dot(sub(old[at(REACH + 2)], join), d) <= 0. {
                continue 'next;
            }
        }
        sharp[i] = true;
        for k in SPAN - REACH..=SPAN + REACH {
            p[(i + n + k - SPAN) % n] = q[k];
        }
    }
    sharp
}
