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

fn mix(a: Point, b: Point, t: f64) -> Point {
    std::array::from_fn(|i| a[i] + t * (b[i] - a[i]))
}

fn flatten(points: [Point; 4]) -> [f64; 8] {
    std::array::from_fn(|i| points[i / 2][i % 2])
}

fn split_at(points: [Point; 4], t: f64) -> [[Point; 4]; 2] {
    let a = mix(points[0], points[1], t);
    let b = mix(points[1], points[2], t);
    let c = mix(points[2], points[3], t);
    let d = mix(a, b, t);
    let e = mix(b, c, t);
    let f = mix(d, e, t);
    [[points[0], a, d, f], [f, e, c, points[3]]]
}

fn basis(t: f64) -> [f64; 4] {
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
    let denominator = u.hypot(v) * x.hypot(y);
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

fn candidate(
    g: &FittedGeometry,
    contour: &[usize],
    edge: &FittedEdge,
    original: [f64; 8],
    faces: [i32; 2],
    source: &OwnedImage,
    labels: &[i32],
    field: &PaintField<'_>,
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
    if projected.windows(2).any(|pair| pair[0][0] > pair[1][0]) { return None; }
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
    if !span.columns.iter().any(|c| c.x + 1. <= split) || !span.columns.iter().any(|c| c.x >= split) {
        return None;
    }
    let samples = span.columns.iter().map(|c| c.observations.len()).sum::<usize>();
    stats.sampled_pixels += samples;
    let penalty = (3. * (4. * samples as f64).ln() + 2. * (span.alternatives as f64).ln()) / 12.;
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
    let (gain_model, fit) = fit(&span, seed::<5>(&span)?, cancel)?;
    if gain_model + penalty >= smooth.min(parent_sse) { return None; }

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
    g: &FittedGeometry, source: &OwnedImage, labels: &[i32], field: &PaintField<'_>, cancel: &AtomicBool,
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
            if references[slot] != [1, 1] { continue; }
            let Some((twin_region, twin_edge)) = reverse[slot] else { continue; };
            if twin_region != edge[2] as usize || twin_edge[2] != region as i64
                || edge[3] != twin_edge[4] || edge[4] != twin_edge[3] { continue; }
            let c = &g.cubics[slots[slot]?];
            let faces = [region as i32, edge[2] as i32];
            if let Some((reference, new)) = candidate(
                g, &face.contour, edge, c.points, faces, source, labels, field, cancel, &mut stats
            ) {
                if super::source_split::interior_sample(&g.regions[twin_region].contour, twin_edge, new.node).is_none() {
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
}
