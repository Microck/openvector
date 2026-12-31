use super::{sample, PaintField, Point};
use super::source_split::SourceSplit;
use crate::{contour_fitting::{FittedEdge, FittedGeometry}, image_resize::OwnedImage};
use std::sync::atomic::{AtomicBool, Ordering};

const QUADRATURE: [(f64, f64); 24] = [
    (0.0024063900014893447, 0.0061706148999935454),
    (0.012635722014345263, 0.014265694314466872),
    (0.030862723998633601, 0.022138719408709776),
    (0.05679223649779952, 0.029649292457718371),
    (0.089999007013048526, 0.036673240705540205),
    (0.12993790421072282, 0.043095080765976644),
    (0.17595317403151223, 0.048809326052057032),
    (0.22728926430558022, 0.053722135057982803),
    (0.28310324618697746, 0.057752834026862807),
    (0.3424786601519183, 0.06083523646390171),
    (0.40444056626319186, 0.062918728173414151),
    (0.46797155356869719, 0.063969097673376107),
    (0.53202844643130276, 0.063969097673376107),
    (0.5955594337368082, 0.062918728173414151),
    (0.6575213398480817, 0.06083523646390171),
    (0.71689675381302254, 0.057752834026862807),
    (0.77271073569441984, 0.053722135057982803),
    (0.82404682596848777, 0.048809326052057032),
    (0.87006209578927718, 0.043095080765976644),
    (0.91000099298695147, 0.036673240705540205),
    (0.94320776350220048, 0.029649292457718371),
    (0.96913727600136634, 0.022138719408709776),
    (0.98736427798565474, 0.014265694314466872),
    (0.99759360999851066, 0.0061706148999935454),
];


#[derive(Debug, Default)]
struct SearchStats {
    considered: usize,
    eligible: usize,
    sampled_pixels: usize,
    pruned: usize,
    compared: usize,
    accepted: usize,
}

struct Observation {
    row: f64,
    coverage: f64,
    contrast_squared: f64,
}

struct Column {
    x: f64,
    parent: [f64; QUADRATURE.len()],
    observations: Vec<Observation>,
}

struct Span {
    endpoints: [Point; 2],
    split: f64,
    columns: Vec<Column>,
    alternatives: usize,
}

impl Span {
    /// Each piece has two free handles, and a column of pixels gives one height.
    /// With a single column on a side, its handles could swing the piece either way.
    fn shows_both_sides(&self) -> bool {
        self.columns.iter().filter(|c| c.x + 1. <= self.split).count() >= 2
            && self.columns.iter().filter(|c| c.x >= self.split).count() >= 2
    }
}

pub(super) fn mix(a: Point, b: Point, t: f64) -> Point {
    std::array::from_fn(|i| a[i] + t * (b[i] - a[i]))
}

pub(super) fn flatten(points: [Point; 4]) -> [f64; 8] {
    std::array::from_fn(|i| points[i / 2][i % 2])
}

pub(super) fn split_at(points: [Point; 4], t: f64) -> [[Point; 4]; 2] {
    let a = mix(points[0], points[1], t);
    let b = mix(points[1], points[2], t);
    let c = mix(points[2], points[3], t);
    let d = mix(a, b, t);
    let e = mix(b, c, t);
    let f = mix(d, e, t);
    [[points[0], a, d, f], [f, e, c, points[3]]]
}

pub(super) fn basis(t: f64) -> [f64; 4] {
    let u = 1. - t;
    [u * u * u, 3. * t * u * u, 3. * t * t * u, t * t * t]
}

fn sample_at_x(curve: &[f64; 8], x: f64) -> (f64, Point) {
    // The projected control polygon is monotone. Bisect its parameter.
    let (mut lo, mut hi) = (0., 1.);
    for _ in 0..24 {
        let t = (lo + hi) / 2.;
        if sample(curve, t)[0] < x { lo = t; } else { hi = t; }
    }
    let t = (lo + hi) / 2.;
    (t, sample(curve, t))
}

fn turn(previous: Point, center: Point, next: Point) -> f64 {
    let [u, v] = std::array::from_fn::<_, 2, _>(|i| center[i] - previous[i]);
    let [x, y] = std::array::from_fn::<_, 2, _>(|i| next[i] - center[i]);
    let denominator = libm::hypot(u, v) * libm::hypot(x, y);
    if denominator > 0. { 1. - ((u * x + v * y) / denominator).clamp(-1., 1.) } else { 0. }
}

fn choose_split(
    g: &FittedGeometry,
    contour: &[usize],
    edge: &FittedEdge,
    axis: usize,
    left: f64,
    right: f64,
) -> Option<(usize, f64, usize)> {
    let first = edge[5] as usize;
    let last = edge[6] as usize;
    let count = if last >= first { last - first } else { contour.len() - first + last };
    let at = |i: usize| contour[(first + i) % contour.len()];
    let point = |i: usize| {
        let n = &g.nodes[at(i)];
        [n.x, n.y]
    };
    let mut best = None::<(usize, f64, f64)>;
    let mut alternatives = 0;
    for i in 1..count {
        let id = at(i);
        if g.nodes[id].kind != 2 || g.nodes[id].cubic != edge[0] as i32 { continue; }
        let p = point(i);
        if !(p[axis] >= left.ceil() + 1. && p[axis] <= right.floor() - 1.) { continue; }
        alternatives += 1;
        let strength = turn(point(i - 1), p, point(i + 1));
        if strength > 0. && best.is_none_or(|(_, _, old)| strength > old) {
            best = Some((id, p[axis], strength));
        }
    }
    best.map(|(id, x, _)| (id, x, alternatives))
}

fn observations(
    src: &OwnedImage,
    labels: &[i32],
    field: &PaintField<'_>,
    faces: [i32; 2],
    axis: usize,
    curve: &[f64; 8],
    cancel: &AtomicBool,
) -> Option<Vec<Column>> {
    let limit = if axis == 0 { src.height } else { src.width };
    let mut columns = Vec::new();
    for x in curve[0].ceil() as usize..curve[6].floor() as usize {
        if cancel.load(Ordering::Relaxed) { return None; }
        let y0 = sample_at_x(curve, x as f64).1[1];
        let y1 = sample_at_x(curve, x as f64 + 1.).1[1];
        let parent = QUADRATURE.map(|(u, _)| sample_at_x(curve, x as f64 + u).1[1]);
        let min = parent.iter().copied().fold(y0.min(y1), f64::min);
        let max = parent.iter().copied().fold(y0.max(y1), f64::max);
        let mut rows = Vec::new();
        for row in (min - 1.).floor().max(0.) as usize..(max + 1.).ceil().min(limit as f64) as usize {
            let (col, row_image) = if axis == 0 { (x, row) } else { (row, x) };
            let index = row_image * src.width + col;
            if !faces.contains(&labels[index]) { continue; }
            let at = [col as f64 + 0.5, row_image as f64 + 0.5];
            let colors = faces.map(|face| {
                let base = field.colors[face as usize];
                let delta = field.delta(face, at);
                std::array::from_fn::<_, 4, _>(|i| f64::from(base[i] + delta[i]))
            });
            let delta = std::array::from_fn::<_, 4, _>(|i| colors[1][i] - colors[0][i]);
            let norm = delta.iter().map(|x| x * x).sum::<f64>();
            if norm == 0. { continue; }
            let dot = (0..4).map(|k| (f64::from(src.bgra[4 * index + k]) - colors[0][k]) * delta[k]).sum::<f64>();
            rows.push(Observation { row: row as f64, coverage: dot / norm, contrast_squared: norm });
        }
        if !rows.is_empty() {
            columns.push(Column { x: x as f64, parent, observations: rows });
        }
    }
    Some(columns)
}

fn coverage(y: &[f64; QUADRATURE.len()], row: f64) -> f64 {
    y.iter().zip(QUADRATURE).map(|(&height, (_, w))| w * (row + 1. - height).clamp(0., 1.)).sum()
}

fn model<const N: usize>(span: &Span, x: f64) -> (f64, [f64; N]) {
    let [[a, y0], [b, y1]] = span.endpoints;
    let mut weights = [0.; N];
    let base;
    if N == 2 {
        let [u, v, w, z] = basis((x - a) / (b - a));
        base = u * y0 + z * y1;
        weights[0] = v;
        weights[1] = w;
    } else if N == 4 {
        // Two pieces that share a tangent: [near handle, join, slope, far handle].
        if x < span.split {
            let step = (span.split - a) / 3.;
            let [u, v, w, z] = basis((x - a) / (span.split - a));
            base = u * y0;
            weights[0] = v;
            weights[1] = w + z;
            weights[2] = -w * step;
        } else {
            let step = (b - span.split) / 3.;
            let [u, v, w, z] = basis((x - span.split) / (b - span.split));
            base = z * y1;
            weights[1] = u + v;
            weights[2] = v * step;
            weights[3] = w;
        }
    } else if x < span.split {
        let [u, v, w, z] = basis((x - a) / (span.split - a));
        base = u * y0;
        weights[0] = v;
        weights[1] = w;
        weights[2] = z;
    } else {
        let [u, v, w, z] = basis((x - span.split) / (b - span.split));
        base = z * y1;
        weights[2] = u;
        weights[3] = v;
        weights[4] = w;
    }
    (base, weights)
}

fn solve<const N: usize>(mut matrix: [[f64; N]; N], mut rhs: [f64; N]) -> Option<[f64; N]> {
    let ridge = f64::EPSILON * (0..N).map(|i| matrix[i][i]).fold(1., f64::max);
    for (i, row) in matrix.iter_mut().enumerate() { row[i] += ridge; }
    for i in 0..N {
        let pivot = matrix[i][i];
        if !pivot.is_finite() || pivot <= 0. { return None; }
        for j in i + 1..N {
            let scale = matrix[j][i] / pivot;
            for k in i + 1..N { matrix[j][k] -= scale * matrix[i][k]; }
            rhs[j] -= scale * rhs[i];
        }
    }
    let mut fit = [0.; N];
    for i in (0..N).rev() {
        fit[i] = (rhs[i] - (i + 1..N).map(|j| matrix[i][j] * fit[j]).sum::<f64>()) / matrix[i][i];
    }
    fit.iter().all(|v| v.is_finite()).then_some(fit)
}

fn add_normal<const N: usize>(
    h: &mut [[f64; N]; N], rhs: &mut [f64; N], j: [f64; N], residual: f64, weight: f64,
) {
    for i in 0..N {
        rhs[i] += j[i] * residual * weight;
        for k in 0..N { h[i][k] += j[i] * j[k] * weight; }
    }
}

fn measure<const N: usize>(
    span: &Span, params: [f64; N], normal: Option<(&mut [[f64; N]; N], &mut [f64; N])>,
) -> Option<f64> {
    let mut normal = normal;
    let mut sse = 0.;
    for column in &span.columns {
        let values = QUADRATURE.map(|(u, _)| model::<N>(span, column.x + u));
        let y = values.map(|(base, coeff)| base + coeff.iter().zip(params).map(|(a, b)| a * b).sum::<f64>());
        if y.iter().zip(column.parent).any(|(actual, parent)| (actual - parent).abs() > 1.) { return None; }
        for pixel in &column.observations {
            let predicted = coverage(&y, pixel.row);
            let residual = pixel.coverage - predicted;
            sse += pixel.contrast_squared * residual * residual;
            if let Some((matrix, rhs)) = normal.as_mut() {
                let mut derivative = [0.; N];
                for ((&height, (_, coeff)), (_, w)) in y.iter().zip(&values).zip(QUADRATURE) {
                    if pixel.row < height && height < pixel.row + 1. {
                        for i in 0..N { derivative[i] -= w * coeff[i]; }
                    }
                }
                add_normal(matrix, rhs, derivative, residual, pixel.contrast_squared);
            }
        }
    }
    Some(sse)
}

fn seed<const N: usize>(span: &Span) -> Option<[f64; N]> {
    let mut matrix = [[0.; N]; N];
    let mut rhs = [0.; N];
    for column in &span.columns {
        for ((u, w), parent) in QUADRATURE.into_iter().zip(column.parent) {
            let (base, weights) = model(span, column.x + u);
            add_normal(&mut matrix, &mut rhs, weights, parent - base, w);
        }
    }
    solve(matrix, rhs)
}

fn fit<const N: usize>(span: &Span, mut params: [f64; N], cancel: &AtomicBool) -> Option<(f64, [f64; N])> {
    let mut score = measure(span, params, None)?;
    for _ in 0..8 {
        if cancel.load(Ordering::Relaxed) { return None; }
        let mut matrix = [[0.; N]; N];
        let mut rhs = [0.; N];
        measure(span, params, Some((&mut matrix, &mut rhs)))?;
        let delta = solve(matrix, rhs)?;
        let peak = delta.iter().map(|x| x.abs()).fold(0., f64::max);
        let mut step = 1. / (2. * peak).max(1.);
        let mut moved = false;
        while step * peak >= 0.005 {
            let candidate = std::array::from_fn(|i| params[i] + step * delta[i]);
            if let Some(next) = measure(span, candidate, None).filter(|v| *v < score) {
                params = candidate;
                score = next;
                moved = true;
                break;
            }
            step *= 0.5;
        }
        if !moved { break; }
    }
    Some((score, params))
}

/// Fit a corner at the split if the source supports one. A bend that one cubic
/// cannot follow is not a corner, so two pieces that share a tangent compete too.
fn corner(span: &Span, smooth: f64, cancel: &AtomicBool) -> Option<[f64; 5]> {
    let samples = span.columns.iter().map(|c| c.observations.len()).sum::<usize>() as f64;
    // A column shows one height of the edge, however many rows it has. The corner's
    // five parameters can match that many heights exactly on any edge, by a zigzag if
    // need be. Only the heights beyond those count as evidence.
    let heights = span.columns.len().saturating_sub(5) as f64;
    // Added freedom must repay its parameters (BIC) against the quantization
    // variance and against the residual variance that this span itself shows.
    let repays = |simple: f64, sharp: f64, parameters: f64, alternatives: usize| {
        let cost = parameters * libm::log(4. * samples) + 2. * libm::log(alternatives as f64);
        sharp + cost / 12. < simple && heights * libm::log(simple / sharp) > cost
    };
    let (sharp, params) = fit(span, seed::<5>(span)?, cancel)?;
    if !repays(smooth, sharp, 3., span.alternatives) { return None; }
    let bend = seed::<4>(span).and_then(|p| fit(span, p, cancel));
    // The bend already sits at the chosen split, so only the parameter counts.
    // Without a fitted bend there is nothing to show that the corner is needed.
    bend.is_some_and(|(bend, _)| repays(bend, sharp, 1., 1)).then_some(params)
}

/// The end of a square arm, drawn as one curve, has two corners and one cubic cannot
/// shape both. The pixel boundary shows such an end as three straight runs, out,
/// across and back. Cut the curve halfway across. The pieces still draw the same
/// curve, and the coverage fit then moves each.
fn square_end(
    g: &FittedGeometry, contour: &[usize], edge: &FittedEdge, points: [Point; 4], grid: &[f32],
) -> Option<(SourceSplit, SourceSplit)> {
    let (first, last) = (edge[5] as usize, edge[6] as usize);
    let count = if last >= first { last - first } else { contour.len() - first + last };
    let at = |i: usize| contour[(first + i) % contour.len()];
    let place = |i: usize| grid.get(2 * at(i)..2 * at(i) + 2).map(|p| [p[0], p[1]]);
    let mut runs: Vec<([f32; 2], usize)> = Vec::new();
    for i in 1..=count {
        let (a, b) = (place(i - 1)?, place(i)?);
        let step = [b[0] - a[0], b[1] - a[1]];
        if runs.last().is_none_or(|run| run.0 != step) { runs.push((step, i - 1)); }
    }
    let [(out, _), (_, corner), (back, end)] = runs[..] else { return None; };
    if out != [-back[0], -back[1]] { return None; }
    let node = at((corner + end) / 2);
    let curve = flatten(points);
    let gap = |t: f64| {
        let p = sample(&curve, t);
        libm::hypot(p[0] - g.nodes[node].x, p[1] - g.nodes[node].y)
    };
    let t = (1..64).map(|i| f64::from(i) / 64.).min_by(|&a, &b| gap(a).total_cmp(&gap(b)))?;
    let split = || SourceSplit { slot: edge[0] as usize, node, curves: split_at(points, t).map(flatten) };
    Some((split(), split()))
}

fn candidate(
    g: &FittedGeometry,
    contour: &[usize],
    edge: &FittedEdge,
    original: [f64; 8],
    faces: [i32; 2],
    source: &OwnedImage,
    labels: &[i32],
    field: &PaintField<'_>,
    grid: &[f32],
    cancel: &AtomicBool,
    stats: &mut SearchStats,
) -> Option<(SourceSplit, SourceSplit)> {
    let points = std::array::from_fn::<_, 4, _>(|i| [original[2 * i], original[2 * i + 1]]);
    let axis = usize::from((points[3][1] - points[0][1]).abs() > (points[3][0] - points[0][0]).abs());
    let reversed = points[0][axis] > points[3][axis];
    let orient = |p: Point| [p[axis], p[1 - axis]];
    let mut projected = points.map(orient);
    let mut faces = faces;
    if reversed { projected.reverse(); faces.swap(0, 1); }
    if projected.windows(2).any(|pair| pair[0][0] > pair[1][0]) { return square_end(g, contour, edge, points, grid); }
    let endpoints = [projected[0], projected[3]];
    let (node, split, alternatives) = choose_split(g, contour, edge, axis, endpoints[0][0], endpoints[1][0])?;
    // In image coordinates, the forward region is to the right of the directed
    // boundary. Under x/y exchange, the increasing transverse side swaps.
    if axis == 0 { faces.swap(0, 1); }
    let limit = if axis == 0 { source.width } else { source.height };
    if endpoints[0][0] < 0. || endpoints[1][0] > limit as f64 { return None; }
    stats.eligible += 1;
    let parent = flatten(projected);
    let columns = observations(source, labels, field, faces, axis, &parent, cancel)?;
    let span = Span { endpoints, split, columns, alternatives };
    if !span.shows_both_sides() { return None; }
    let samples = span.columns.iter().map(|c| c.observations.len()).sum::<usize>();
    stats.sampled_pixels += samples;
    let penalty = (3. * libm::log(4. * samples as f64) + 2. * libm::log(span.alternatives as f64)) / 12.;
    let (parent_sse, lower_bound) = span.columns.iter().flat_map(|column| {
        column.observations.iter().map(|p| {
            let actual = coverage(&column.parent, p.row);
            let attainable = p.coverage.clamp(0., 1.);
            [p.contrast_squared * (actual - p.coverage).powi(2),
             p.contrast_squared * (attainable - p.coverage).powi(2)]
        })
    }).fold((0., 0.), |(a, b), [p, q]| (a + p, b + q));
    let smooth_seed = seed::<2>(&span)?;
    let smooth_initial = measure(&span, smooth_seed, None)?;
    if parent_sse.min(smooth_initial) <= lower_bound + penalty {
        stats.pruned += 1;
        return None;
    }
    let (smooth, _) = fit(&span, smooth_seed, cancel)?;
    if smooth <= lower_bound + penalty {
        stats.pruned += 1;
        return None;
    }
    stats.compared += 1;
    let fit = corner(&span, smooth.min(parent_sse), cancel)?;

    let children = |a: Point, b: Point, controls: [f64; 2]| {
        let x = a[0];
        let step = (b[0] - x) / 3.;
        [a, [x + step, controls[0]], [x + 2. * step, controls[1]], b]
    };
    let center = [split, fit[2]];
    let proposal = [children(endpoints[0], center, [fit[0], fit[1]]),
                    children(center, endpoints[1], [fit[3], fit[4]])];
    let (t, _) = sample_at_x(&parent, split);
    let reference = split_at(projected, t);
    let world = |mut curves: [[Point; 4]; 2]| {
        if reversed {
            curves.reverse();
            for curve in &mut curves { curve.reverse(); }
        }
        curves.map(|curve| flatten(curve.map(orient)))
    };
    Some((SourceSplit { slot: edge[0] as usize, node, curves: world(reference) },
          SourceSplit { slot: edge[0] as usize, node, curves: world(proposal) }))
}

pub(super) fn proposals(
    g: &FittedGeometry, source: &OwnedImage, labels: &[i32], field: &PaintField<'_>, grid: &[f32], cancel: &AtomicBool,
) -> Option<(Vec<SourceSplit>, Vec<SourceSplit>)> {
    #[cfg(not(target_arch = "wasm32"))]
    let timer = std::env::var_os("OV_DEV_COARSE_MODEL_STATS").map(|_| std::time::Instant::now());
    let slots = super::cubic_slots(g);
    let mut baseline = Vec::new();
    let mut accepted = Vec::new();
    let mut stats = SearchStats::default();
    let mut reverse = vec![None; g.cubic_storage_slots];
    let mut references = vec![[0u8; 2]; g.cubic_storage_slots];
    for (region, face) in g.regions.iter().enumerate() {
        for edge in &face.edges {
            if edge[1] == 0 { continue; }
            let slot = edge[0] as usize;
            let side = usize::from(edge[1] == 2);
            references[slot][side] = references[slot][side].saturating_add(1);
            if side == 1 { reverse[slot] = Some((region, edge)); }
        }
    }
    for (region, face) in g.regions.iter().enumerate() {
        for edge in &face.edges {
            if cancel.load(Ordering::Relaxed) { return None; }
            if edge[1] != 1 || edge[2] < 0 { continue; }
            stats.considered += 1;
            let slot = edge[0] as usize;
            // An island's outline runs once: the face around it holds no edge there.
            let twin = reverse[slot];
            if references[slot] != [1, u8::from(twin.is_some())] { continue; }
            if twin.is_some_and(|(face, twin)| face != edge[2] as usize || twin[2] != region as i64
                || edge[3] != twin[4] || edge[4] != twin[3]) { continue; }
            let c = &g.cubics[slots[slot]?];
            let faces = [region as i32, edge[2] as i32];
            if let Some((reference, new)) = candidate(
                g, &face.contour, edge, c.points, faces, source, labels, field, grid, cancel, &mut stats
            ) {
                if twin.is_some_and(|(face, twin)| super::source_split::interior_sample(&g.regions[face].contour, twin, new.node).is_none()) {
                    continue;
                }
                stats.accepted += 1;
                baseline.push(reference);
                accepted.push(new);
            }
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(timer) = timer {
        eprintln!("coarse-corner-search {:?} seconds={:.6}", stats, timer.elapsed().as_secs_f64());
    }
    (!cancel.load(Ordering::Relaxed)).then_some((baseline, accepted))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_motion_localizes_an_off_grid_sharp_height() {
        let endpoints = [[2., 5.25], [16., 7.375]];
        let split = 9.;
        let sharp_height = 3.625;
        let mut columns = Vec::new();
        for x in 2..16 {
            let x = f64::from(x);
            let parent = QUADRATURE.map(|(u, _)| {
                let b = basis((x + u - 2.) / 14.);
                b[0] * 5.25 + b[1] * 3.6 + b[2] * 4.2 + b[3] * 7.375
            });
            let source = QUADRATURE.map(|(u, _)| {
                let col = x + u;
                if col < split {
                    5.25 + (sharp_height - 5.25) * (col - 2.) / 7.
                } else {
                    sharp_height + (7.375 - sharp_height) * (col - split) / 7.
                }
            });
            let observations = (2..9).map(|row| Observation {
                row: f64::from(row), coverage: coverage(&source, f64::from(row)), contrast_squared: 40_000.,
            }).collect();
            columns.push(Column { x, parent, observations });
        }
        let span = Span { endpoints, split, columns, alternatives: 13 };
        let cancel = AtomicBool::new(false);
        let (smooth, _) = fit(&span, seed::<2>(&span).unwrap(), &cancel).unwrap();
        let (sharp, coordinates) = fit(&span, seed::<5>(&span).unwrap(), &cancel).unwrap();
        assert!(sharp + 10. < smooth);
        assert!((coordinates[2] - sharp_height).abs() < 0.01);
    }

    /// Render an outline to byte coverage, as an antialiased source shows it.
    fn rendered(height: impl Fn(f64) -> f64) -> Span {
        let endpoints = [[2., height(2.)], [22., height(22.)]];
        let columns = (2..22).map(|x| {
            let x = f64::from(x);
            let source = QUADRATURE.map(|(u, _)| height(x + u));
            // The parent cubic follows the outline to within half a pixel.
            let parent = source.map(|y| y + 0.25);
            let observations = (0..16).map(|row| Observation {
                row: f64::from(row),
                coverage: (255. * coverage(&source, f64::from(row))).round() / 255.,
                contrast_squared: 4. * 255. * 255.,
            }).collect();
            Column { x, parent, observations }
        }).collect();
        Span { endpoints, split: 12., columns, alternatives: 19 }
    }

    fn finds_corner(span: &Span) -> bool {
        let cancel = AtomicBool::new(false);
        let (smooth, _) = fit(span, seed::<2>(span).unwrap(), &cancel).unwrap();
        corner(span, smooth, &cancel).is_some()
    }

    #[test]
    fn a_short_straight_edge_has_no_corner() {
        // The ends of this five pixel span lie off a level edge at 5.23. Two pieces
        // could still match every column, but only by swinging around the edge.
        let endpoints = [[37., 5.24], [42., 4.78]];
        let columns = (37..42).map(|x| Column {
            x: f64::from(x),
            parent: QUADRATURE.map(|(u, _)| 5.24 - 0.092 * (f64::from(x) + u - 37.)),
            observations: (3..8).map(|row| Observation {
                row: f64::from(row),
                coverage: (f64::from(row) + 1. - 5.24 + f64::from(x % 2) * 0.02).clamp(0., 1.),
                contrast_squared: 20_000.,
            }).collect(),
        }).collect();
        let span = Span { endpoints, split: 39., columns, alternatives: 2 };
        assert!(!finds_corner(&span));
    }

    #[test]
    fn a_piece_needs_two_whole_columns() {
        let cut_at = |split| Span { split, ..rendered(|x| 4. + 0.2 * (x - 12.).abs()) }.shows_both_sides();
        assert!(cut_at(4.) && cut_at(12.) && cut_at(20.));
        assert!(!cut_at(3.) && !cut_at(3.9) && !cut_at(21.));
    }

    #[test]
    fn a_corner_needs_more_than_a_bend_one_cubic_cannot_follow() {
        assert!(finds_corner(&rendered(|x| 4. + 0.2 * (x - 12.).abs())));
        // A straight edge that runs into an arc, with one tangent at the join.
        let bend = rendered(|x| 4. + 0.03 * (x - 12.).max(0.).powi(2));
        let cancel = AtomicBool::new(false);
        let (smooth, _) = fit(&bend, seed::<2>(&bend).unwrap(), &cancel).unwrap();
        let (sharp, _) = fit(&bend, seed::<5>(&bend).unwrap(), &cancel).unwrap();
        assert!(sharp + 10. < smooth, "one cubic alone would have called this a corner");
        assert!(!finds_corner(&bend));
    }

    #[test]
    fn a_square_end_is_cut_halfway_across_and_a_stepped_end_is_not() {
        use crate::{contour_fitting::{Cubic, FitRegion}, fitting::FitNode};
        let cut = |outline: &[[f32; 2]]| {
            let last = outline.len() - 1;
            let nodes = outline.iter().enumerate().map(|(i, p)| FitNode {
                x: p[0].into(), y: p[1].into(), kind: if i % last == 0 { 4 } else { 2 }, cubic: if i % last == 0 { -1 } else { 0 },
            }).collect();
            let points = [[3., 0.], [-1., 0.], [-1., 4.], [3., 4.]];
            let edge = [0, 1, 1, 0, last as i64, 0, last as i64];
            let contour: Vec<_> = (0..=last).collect();
            let g = FittedGeometry {
                layers: None, cubic_storage_slots: 1, nodes,
                cubics: vec![Cubic { index: 0, points: flatten(points) }],
                regions: vec![FitRegion {
                    bgra: [0; 4], color_index: 0, parent: 1, pixel_count: 1,
                    contour: contour.clone(), boundary: Vec::new(), edges: vec![edge],
                }],
            };
            square_end(&g, &contour, &edge, points, &outline.concat())
        };
        let square = [[3., 0.], [2., 0.], [1., 0.], [0., 0.], [0., 1.], [0., 2.], [0., 3.], [0., 4.], [1., 4.], [2., 4.], [3., 4.]];
        let (_, split) = cut(&square).unwrap();
        assert_eq!(split.node, 5);
        assert_eq!(split.curves[0][6..], [0., 2.]);
        let stepped = [[3., 0.], [2., 0.], [1., 0.], [1., 1.], [0., 1.], [0., 2.], [0., 3.], [1., 3.], [1., 4.], [2., 4.], [3., 4.]];
        assert!(cut(&stepped).is_none());
    }
}
