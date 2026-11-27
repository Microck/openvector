//! Adjust shared Bézier handles to better reproduce source pixel coverage.
//! Coverage fitting holds the partition, endpoints and lines fixed. A final
//! topology check can refit crossed spans. Colors use premultiplied byte
//! units until compared over black and white.
use crate::{contour_fitting::FittedGeometry, image_resize::OwnedImage};
use std::{
    collections::HashSet,
    sync::atomic::{AtomicBool, Ordering},
};
type Point = [f64; 2];
type Color = [f32; 4];
const LINE: usize = usize::MAX;
#[derive(Clone, Copy)]
struct Edge {
    jump: Color,
    curve: usize,
}
#[derive(Clone, Copy)]
struct Piece {
    x: i32,
    edge: u32,
    mid: f32,
    normal: [f32; 2],
    basis: [f32; 2],
}
struct RowPixel {
    before: Color,
    target: Color,
    start: usize,
    end: usize,
}
struct Sample {
    edge: usize,
    jac: [f32; 4],
}
fn mattes(p: Color) -> [f32; 6] {
    std::array::from_fn(|i| if i < 3 { p[i] } else { p[i - 3] + 255. - p[3] })
}
fn next_grid(p: f64, d: f64) -> f64 {
    if d > 0. {
        (p.floor() + 1. - p) / d
    } else if d < 0. {
        (p.ceil() - 1. - p) / d
    } else {
        f64::INFINITY
    }
}
// Split each flattened edge at pixel boundaries. Its signed dy integrates
// coverage; its normal measures the change in coverage when a handle moves.
fn trace_line(
    rows: &mut [Vec<Piece>],
    edge: usize,
    a: Point,
    b: Point,
    t0: f64,
    t1: f64,
    curve: bool,
) {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    if dy == 0. && (!curve || dx == 0.) {
        return;
    }
    let (mut tx, mut ty) = (next_grid(a[0], dx), next_grid(a[1], dy));
    let mut lo = 0.;
    while lo < 1. {
        let hi = 1f64.min(tx.min(ty));
        let mid = (lo + hi) * 0.5;
        let x = a[0] + dx * mid;
        let y = (a[1] + dy * mid).floor() as i32;
        if y >= 0 && (y as usize) < rows.len() && hi > lo {
            let t = t0 + (t1 - t0) * mid;
            let u = 1. - t;
            rows[y as usize].push(Piece {
                x: x.floor() as i32,
                edge: edge as u32,
                mid: (x - x.floor()) as f32,
                normal: [(dy * (hi - lo)) as f32, (-dx * (hi - lo)) as f32],
                basis: [(3. * u * u * t) as f32, (3. * u * t * t) as f32],
            });
        }
        if hi == tx {
            tx += 1. / dx.abs()
        }
        if hi == ty {
            ty += 1. / dy.abs()
        }
        lo = hi;
    }
}
fn sample(p: &[f64; 8], t: f64) -> Point {
    let u = 1. - t;
    std::array::from_fn(|k| {
        u * u * u * p[k]
            + 3. * u * u * t * p[2 + k]
            + 3. * u * t * t * p[4 + k]
            + t * t * t * p[6 + k]
    })
}
// Pixel coordinates are bounded by the image dimensions. Use the same IEEE
// operations on every target: DXF preserves differences lost to SVG rounding.
fn vector_length(x: f64, y: f64) -> f64 {
    (x * x + y * y).sqrt()
}

pub(crate) fn cubic_slots(g: &FittedGeometry) -> Vec<Option<usize>> {
    let mut slots = vec![None; g.cubic_storage_slots];
    for (i, c) in g.cubics.iter().enumerate() {
        slots[c.index] = Some(i)
    }
    slots
}
fn pieces(
    g: &FittedGeometry,
    colors: &[Color],
    height: usize,
    cancel: &AtomicBool,
) -> Option<(Vec<Vec<Piece>>, Vec<Edge>)> {
    let mut rows = vec![Vec::new(); height];
    let mut edges = vec![];
    let mut slots = cubic_slots(g);
    let mut lines = HashSet::new();
    for (i, r) in g.regions.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        for e in &r.edges {
            let j = e[2];
            let other = if j < 0 { [0.; 4] } else { colors[j as usize] };
            let mut jump: Color = std::array::from_fn(|k| colors[i][k] - other[k]);
            if jump == [0.; 4] {
                continue;
            }
            let id = edges.len();
            if e[1] == 0 {
                let (a, b) = (e[3] as usize, e[4] as usize);
                if !lines.insert((a.min(b), a.max(b))) {
                    continue;
                }
                let (a, b) = (&g.nodes[a], &g.nodes[b]);
                edges.push(Edge { jump, curve: LINE });
                trace_line(&mut rows, id, [a.x, a.y], [b.x, b.y], 0., 0., false)
            } else {
                let Some(c) = slots[e[0] as usize].take() else {
                    continue;
                };
                if e[1] == 2 {
                    jump = jump.map(|v| -v)
                }
                edges.push(Edge {
                    jump,
                    curve: if j < 0 { LINE } else { c },
                });
                let p = &g.cubics[c].points;
                let length = (0..3)
                    .map(|k| vector_length(p[2 * k + 2] - p[2 * k], p[2 * k + 3] - p[2 * k + 1]))
                    .sum::<f64>();
                let count = ((2. * length).ceil() as usize).max(2);
                let mut a = [p[0], p[1]];
                for k in 0..count {
                    let t = (k + 1) as f64 / count as f64;
                    let b = sample(p, t);
                    trace_line(&mut rows, id, a, b, k as f64 / count as f64, t, j >= 0);
                    a = b
                }
            }
        }
    }
    Some((rows, edges))
}
// Scan left to right. Each crossing contributes a color change to the rest
// of the row, and a fractional change to the pixel containing the crossing.
// Only pixels touched by a movable curve need a residual or Jacobian.
fn observations(
    rows: Vec<Vec<Piece>>,
    edges: &[Edge],
    w: usize,
    bgra: &[u8],
    cancel: &AtomicBool,
) -> Option<(Vec<RowPixel>, Vec<Sample>)> {
    let mut pixels = vec![];
    let mut terms = vec![];
    for (y, mut row) in rows.into_iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        row.sort_unstable_by_key(|p| (p.x, p.edge));
        let mut color = [0.; 4];
        for run in row.chunk_by(|a, b| a.x == b.x) {
            let x = run[0].x;
            if x >= w as i32 {
                break;
            }
            let mut before = color;
            let start = terms.len();
            for span in run.chunk_by(|a, b| a.edge == b.edge) {
                let edge = span[0].edge as usize;
                let e = &edges[edge];
                let mut jac = [0.; 4];
                for piece in span {
                    let dy = piece.normal[0];
                    for k in 0..4 {
                        let change = -dy * e.jump[k];
                        before[k] += change * (1. - piece.mid);
                        color[k] += change;
                        jac[k] += piece.normal[k % 2] * piece.basis[k / 2];
                    }
                }
                if e.curve != LINE && x >= 0 {
                    terms.push(Sample { edge, jac })
                }
            }
            if terms.len() != start {
                let off = 4 * (y * w + x as usize);
                let target = std::array::from_fn(|k| bgra[off + k] as f32);
                pixels.push(RowPixel {
                    before,
                    target,
                    start,
                    end: terms.len(),
                });
            }
        }
    }
    Some((pixels, terms))
}
// The partition uses the reference fit cost. After its knots are fixed,
// one interior sample determines a quadratic, and two determine a cubic.
fn interpolate_short_spans(g: &mut FittedGeometry, original: &mut [[f64; 8]]) {
    let mut slots = cubic_slots(g);
    for region in &g.regions {
        let n = region.contour.len();
        for e in &region.edges {
            if e[1] == 0 {
                continue;
            }
            let Some(slot) = slots[e[0] as usize].take() else {
                continue;
            };
            let start = e[5] as usize;
            let steps = (e[6] as usize + n - start) % n;
            let at = |j: usize| {
                let i = if e[1] == 2 { steps - j } else { j };
                let v = &g.nodes[region.contour[(start + i) % n]];
                [v.x, v.y]
            };
            let length = |a: Point, b: Point| vector_length(a[0] - b[0], a[1] - b[1]);
            // The fitted interval can reconstruct its final quadratic endpoint
            // a few ulps away from the shared node. Use the graph knots for
            // both incidences before checking contacts or adjusting handles.
            let a = at(0);
            let z = at(steps);
            let p = &mut g.cubics[slot].points;
            p[..2].copy_from_slice(&a);
            p[6..].copy_from_slice(&z);
            original[slot] = *p;
            if !(2..=3).contains(&steps) { continue; }
            let b = at(1);
            let c = at(2);
            let (ab, bc) = (length(a, b), length(b, c));
            let last = if steps == 3 { length(c, z) } else { 0. };
            let total = ab + bc + last;
            if ab == 0. || bc == 0. || (steps == 3 && last == 0.) {
                continue;
            }
            let t = ab / total;
            let u = 1. - t;
            if steps == 2 && t > 0. && t < 1. {
                for k in 0..2 {
                    let m = (b[k] - u * u * a[k] - t * t * z[k]) / (2. * u * t);
                    p[2 + k] = (a[k] + 2. * m) / 3.;
                    p[4 + k] = (z[k] + 2. * m) / 3.;
                }
            }
            if steps == 3 {
                let s = (ab + bc) / total;
                if !(0. < t && t < s && s < 1.) {
                    continue;
                }
                let v = 1. - s;
                let (b1, b2, c1, c2) = (
                    3. * u * u * t,
                    3. * u * t * t,
                    3. * v * v * s,
                    3. * v * s * s,
                );
                let det = 9. * u * t * v * s * (s - t);
                for k in 0..2 {
                    let y = b[k] - u * u * u * a[k] - t * t * t * z[k];
                    let w = c[k] - v * v * v * a[k] - s * s * s * z[k];
                    p[2 + k] = (y * c2 - w * b2) / det;
                    p[4 + k] = (b1 * w - c1 * y) / det;
                }
            }
            // Nearly coincident samples can extrapolate far beyond the
            // traced ink. An interpolant must stay within its source cells.
            if !crate::curve_topology::in_sample_cells(p, &[a, b, c, z]) {
                *p = original[slot];
            }
        }
    }
}
pub(super) fn refine(
    g: &mut FittedGeometry,
    source: &OwnedImage,
    straight: &[[u8; 4]],
    reference: &[f32],
    cancel: &AtomicBool,
) -> Option<()> {
    if g.cubics.is_empty() {
        return crate::curve_topology::repair_crossings(g,reference,cancel);
    }
    let mut original = g.cubics.iter().map(|c| c.points).collect::<Vec<_>>();
    interpolate_short_spans(g, &mut original);
    let colors = straight
        .iter()
        .map(|&[b, g, r, a]| {
            let scale = f32::from(a) / 255.;
            [
                f32::from(b) * scale,
                f32::from(g) * scale,
                f32::from(r) * scale,
                f32::from(a),
            ]
        })
        .collect::<Vec<_>>();
    let (width, height, bgra) = (source.width, source.height, &source.bgra);

    let (rows, edges) = pieces(g, &colors, height, cancel)?;
    let (pixels, terms) = observations(rows, &edges, width, bgra, cancel)?;
    let n = g.cubics.len();
    let mut gradient = vec![[0f64; 4]; n];
    let mut diagonal = gradient.clone();
    for px in &pixels {
        let samples = &terms[px.start..px.end];
        let goal = mattes(px.target);
        let pred = mattes(px.before).map(|x| x.clamp(0., 255.));
        let mut sum = [0f32; 6];
        for s in samples {
            let contrast = edges[s.edge].jump;
            let norm = s.jac.iter().map(|v| v.abs()).sum::<f32>();
            for k in 0..6 {
                let j = contrast[k % 3] - if k < 3 { 0. } else { contrast[3] };
                sum[k] += j.abs() * norm
            }
        }
        for s in samples {
            let e = &edges[s.edge];
            let j = std::array::from_fn::<_, 6, _>(|k| {
                e.jump[k % 3] - if k < 3 { 0. } else { e.jump[3] }
            });
            let mut residual = 0.;
            let mut weight = 0.;
            for k in 0..6 {
                residual += j[k] * (goal[k] - pred[k]);
                weight += j[k].abs() * sum[k]
            }
            for k in 0..4 {
                gradient[e.curve][k] += f64::from(s.jac[k] * residual);
                diagonal[e.curve][k] += f64::from(s.jac[k].abs() * weight)
            }
        }
    }
    // A diagonal upper bound on JᵀJ accounts for several curves affecting
    // the same pixel. Limit each handle to half a source pixel for this one
    // linearization of the coverage integral.
    let mut steps = gradient;
    for (d, h) in steps.iter_mut().zip(diagonal) {
        for k in 0..4 {
            d[k] = if h[k] > 0. { d[k] / h[k] } else { 0. }
        }
        for xy in d.as_chunks_mut::<2>().0 {
            let factor = (vector_length(xy[0], xy[1]) * 2.).max(1.);
            xy[0] /= factor;
            xy[1] /= factor
        }
    }
    // A color improvement on a light matte must not hide a worse dark
    // silhouette. Test each local proposal on both mattes and on alpha.
    let mut gain = vec![[0f64; 3]; n];
    for px in &pixels {
        let goal = mattes(px.target);
        let base = mattes(px.before).map(|v| v.clamp(0., 255.));
        for s in &terms[px.start..px.end] {
            let e = &edges[s.edge];
            let change = (0..4)
                .map(|k| s.jac[k] as f64 * steps[e.curve][k])
                .sum::<f64>() as f32;
            let gain = &mut gain[e.curve];
            for k in 0..6 {
                let shift = change * (e.jump[k % 3] - if k < 3 { 0. } else { e.jump[3] });
                gain[k / 3] += f64::from(
                    (base[k] - goal[k]).abs() - ((base[k] + shift).clamp(0., 255.) - goal[k]).abs(),
                )
            }
            let a = px.before[3].clamp(0., 255.);
            gain[2] += f64::from(
                (a - px.target[3]).abs()
                    - ((a + e.jump[3] * change).clamp(0., 255.) - px.target[3]).abs(),
            );
        }
    }
    for ((curve, step), gain) in g.cubics.iter_mut().zip(steps).zip(gain) {
        if gain.iter().all(|&v| v >= 0.) && gain.iter().any(|&v| v > 0.) {
            for (coordinate, delta) in curve.points[2..6].iter_mut().zip(step) {
                *coordinate += delta;
            }
        }
    }
    crate::curve_topology::retain_disjoint(g, &original, height, cancel);
    crate::curve_topology::repair_crossings(g,reference,cancel)?;
    (!cancel.load(Ordering::Relaxed)).then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contour_fitting::{Cubic, FitRegion};
    use crate::fitting::FitNode;

    #[test]
    fn reversed_shared_span_uses_graph_knots_even_when_coverage_is_rejected() {
        let nodes = [(0., 2.), (1., 1.), (2., 2.), (2., 4.)]
            .map(|(x, y)| FitNode { x, y, kind: 0, cubic: -1 });
        let points = [2., 2_f64.next_up(), 2., 1., 1., 1., 0., 2_f64.next_down()];
        let region = FitRegion {
            bgra: [0; 4], pixel_count: 1, color_index: 0, parent: -1,
            contour: vec![0, 1, 2, 3], boundary: vec![], edges: vec![[0, 2, -1, 0, 2, 0, 2]],
        };
        let mut geometry = FittedGeometry {
            cubic_storage_slots: 1, cubics: vec![Cubic { index: 0, points }],
            nodes: nodes.into(), regions: vec![region],
        };
        let mut baseline = [points];
        interpolate_short_spans(&mut geometry, &mut baseline);
        for p in [baseline[0], geometry.cubics[0].points] {
            assert_eq!([p[0], p[1], p[6], p[7]], [2., 2., 0., 2.]);
        }
        assert_eq!(baseline[0][2..6], points[2..6]);
    }
}
