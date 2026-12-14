//! Fit shared contour points to the source pixel coverage on white and black.
//! A frame constraint and topology checks preserve the partition.
use crate::{contour_fitting::FittedGeometry, image_resize::OwnedImage};
use std::{
    collections::HashSet,
    sync::atomic::{AtomicBool, Ordering},
};
type Point = [f64; 2];
type Color = [f32; 4];
const LINE: usize = usize::MAX;

#[path = "curve_source_split.rs"]
mod source_split;
#[path = "curve_source_model.rs"]
mod source_model;
#[derive(Clone, Copy)]
struct Edge {
    jump: Color,
    faces: [i32; 2],
    curve: usize,
    ends: [usize; 2],
}
#[derive(Clone, Copy)]
struct Piece {
    x: i32,
    edge: u32,
    mid: f32,
    normal: [f32; 2],
    parameter: f32,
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
fn trace_line(rows: &mut [Vec<Piece>], edge: usize, a: Point, b: Point, t0: f64, t1: f64) {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    if dy == 0. && dx == 0. {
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

            rows[y as usize].push(Piece {
                x: x.floor() as i32,
                edge: edge as u32,
                mid: (x - x.floor()) as f32,
                normal: [(dy * (hi - lo)) as f32, (-dx * (hi - lo)) as f32],
                parameter: t as f32,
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
pub(crate) fn cubic_endpoints(g: &FittedGeometry) -> Option<Vec<[usize; 2]>> {
    let mut ends = vec![[0; 2]; g.cubics.len()];
    let slots = cubic_slots(g);
    for r in &g.regions {
        for e in &r.edges {
            if e[1] != 0 {
                let mut ab = [e[3] as usize, e[4] as usize];
                if e[1] == 2 {
                    ab.swap(0, 1);
                }
                ends[slots[e[0] as usize]?] = ab;
            }
        }
    }
    Some(ends)
}
type RegionPaints = crate::region_gradient::RegionPaints;

struct PaintField<'a> {
    colors: &'a [Color],
    paints: &'a RegionPaints,
}

impl PaintField<'_> {
    fn has(&self, face: i32) -> bool {
        face >= 0 && self.paints.contains_key(&(face as usize))
    }

    /// The spatial contribution relative to the constant scan, premultiplied
    /// with the same region alpha. The two sides use this exact value in both
    /// the area prediction and the coordinate Jacobian.
    fn delta(&self, face: i32, pixel: Point) -> Color {
        if face < 0 { return [0.; 4]; }
        let Some(paint) = self.paints.get(&(face as usize)) else { return [0.; 4]; };
        let base = self.colors[face as usize];
        let [r, g, b] = paint.rgb_at(pixel);
        let alpha = base[3] / 255.;
        [b as f32 * alpha - base[0], g as f32 * alpha - base[1], r as f32 * alpha - base[2], 0.]
    }
}

fn pieces(
    g: &FittedGeometry,
    field: &PaintField<'_>,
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
            let other = if j < 0 { [0.; 4] } else { field.colors[j as usize] };
            let mut jump: Color = std::array::from_fn(|k| field.colors[i][k] - other[k]);
            if jump == [0.; 4] && !field.has(i as i32) && !field.has(j as i32) {
                continue;
            }
            let id = edges.len();
            if e[1] == 0 {
                let (a, b) = (e[3] as usize, e[4] as usize);
                if !lines.insert((a.min(b), a.max(b))) {
                    continue;
                }
                let (a, b) = (&g.nodes[a], &g.nodes[b]);
                edges.push(Edge {
                    jump,
                    faces: [i as i32, j as i32],
                    curve: LINE,
                    ends: [e[3] as usize, e[4] as usize],
                });
                trace_line(&mut rows, id, [a.x, a.y], [b.x, b.y], 0., 1.)
            } else {
                let Some(c) = slots[e[0] as usize].take() else {
                    continue;
                };
                if e[1] == 2 {
                    jump = jump.map(|v| -v)
                }
                edges.push(Edge {
                    jump,
                    faces: if e[1]==2 {[j as i32,i as i32]} else {[i as i32,j as i32]},
                    curve: c,
                    ends: if e[1] == 2 {
                        [e[4] as usize, e[3] as usize]
                    } else {
                        [e[3] as usize, e[4] as usize]
                    },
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
                    trace_line(&mut rows, id, a, b, k as f64 / count as f64, t);
                    a = b
                }
            }
        }
    }
    Some((rows, edges))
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
            if !(2..=3).contains(&steps) {
                continue;
            }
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
pub(crate) const PATH_UNITS: f64 = 16.;

/// Short integer coordinates are useful only where the same boundaries survive.
/// A rejected proposal keeps the finer position for all faces sharing the knot.
pub(super) fn quantize_coordinates(g: &mut FittedGeometry, cancel: &AtomicBool) -> Option<()> {
    let mut grid = std::collections::HashMap::new();
    let mut coordinates = |v: f64| -> Option<(f64, f64)> {
        *grid.entry(v.to_bits()).or_insert_with(|| {
            let fine = crate::decimal_format::stream_hundredths(v)? as f64 / 100.;
            Some((fine, (fine * PATH_UNITS).round_ties_even() / PATH_UNITS))
        })
    };
    let mut original = g.clone();
    for face in &g.regions {
        for edge in &face.edges {
            for &id in &edge[3..=4] {
                let old = &mut original.nodes[id as usize];
                let new = &mut g.nodes[id as usize];
                (old.x, new.x) = coordinates(old.x)?;
                (old.y, new.y) = coordinates(old.y)?;
            }
        }
    }
    for (old, new) in original.cubics.iter_mut().zip(&mut g.cubics) {
        for (a, b) in old.points.iter_mut().zip(&mut new.points) {
            (*a, *b) = coordinates(*a)?;
        }
    }
    crate::curve_topology::restrict_coordinates(&original, g, cancel)
}

pub(super) fn refine(
    g: &mut FittedGeometry,
    source: &OwnedImage,
    straight: &[[u8; 4]],
    paints: &RegionPaints,
    reference: &[f32],
    source_labels: Option<&[i32]>,
    cancel: &AtomicBool,
) -> Option<()> {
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
    crate::curve_topology::retain_disjoint(g, &original, source.height, cancel);
    crate::curve_topology::repair_crossings(g, reference, cancel)?;
    let field = PaintField { colors: &colors, paints };
    let mut baseline = g.clone();
    if let Some(labels) = source_labels {
        let (subdivided, proposals) = source_model::proposals(g, source, labels, &field, cancel)?;
        if !proposals.is_empty() {
            source_split::publish_splits(&mut baseline, &subdivided)?;
            source_split::publish_splits(g, &proposals)?;
            crate::curve_topology::restrict_coordinates(&baseline, g, cancel)?;
        }
    }
    fit_coordinates(g, source, &field, cancel)?;
    crate::curve_topology::damp_coordinates(&baseline, g, MIN_COORDINATE_MOVE, cancel)?;
    crate::curve_topology::repair_crossings(g, reference, cancel)?;
    (!cancel.load(Ordering::Relaxed)).then_some(())
}

#[derive(Clone, Copy)]
struct CoordinateTerm {
    site: usize,
    contrast: usize,
    direction: [f32; 2],
}
struct CoveragePixel {
    from: usize,
    to: usize,
    residual: [f32; 6],
}
struct Linearization {
    pixels: Vec<CoveragePixel>,
    terms: Vec<CoordinateTerm>,
    contrasts: Vec<[f32; 6]>,
    loss: f64,
}

fn linearize(
    geometry: &FittedGeometry,
    source: &OwnedImage,
    field: &PaintField<'_>,
    sites: &[usize],
    handles: usize,
    cancel: &AtomicBool,
) -> Option<Linearization> {
    let (rows, edges) = pieces(geometry, field, source.height, cancel)?;
    let mut contrasts: Vec<_> = edges
        .iter()
        .map(|e| std::array::from_fn(|k| e.jump[k % 3] - if k < 3 { 0. } else { e.jump[3] }))
        .collect();
    let spatial_sides: Vec<_> = edges.iter().map(|edge| edge.faces.map(|face| field.has(face))).collect();
    let mut pixels = Vec::new();
    let mut terms = Vec::new();
    let mut loss = 0.;
    let mut last_spatial_event = if field.paints.is_empty() { Vec::new() } else { vec![0i32; field.colors.len()] };
    #[cfg(not(target_arch = "wasm32"))]
    let diagnose = std::env::var_os("OV_DEV_COARSE_MODEL_STATS").is_some();
    #[cfg(target_arch = "wasm32")]
    let diagnose = false;
    let (mut max_active, mut past_last) = (0, 0);
    for (y, mut row) in rows.into_iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        row.sort_unstable_by_key(|p| (p.x, p.edge));
        if !last_spatial_event.is_empty() {
            for p in &row {
                if p.normal[0] == 0. { continue; }
                let index = p.edge as usize;
                for (face, use_field) in edges[index].faces.into_iter().zip(spatial_sides[index]) {
                    if use_field {
                        last_spatial_event[face as usize] = p.x;
                    }
                }
            }
        }
        let mut spans = row.chunk_by(|a, b| a.x == b.x).peekable();
        let mut scan = [0f32; 4];
        let mut spatial_area = std::collections::BTreeMap::<i32, f64>::new();
        for x in 0..source.width {
            let start = terms.len();
            let pixel = [x as f64 + 0.5, y as f64 + 0.5];
            let mut predicted = scan;
            if diagnose {
                max_active = max_active.max(spatial_area.len());
                let retained = spatial_area.keys().filter(|&&face| last_spatial_event[face as usize] < x as i32).count();
                past_last = past_last.max(retained);
            }
            for (&face, &area) in &spatial_area {
                let delta = field.delta(face, pixel);
                for k in 0..3 {
                    predicted[k] += delta[k] * area as f32;
                }
            }
            while let Some(span) = spans.next_if(|s| s[0].x <= x as i32) {
                let inside = span[0].x == x as i32;
                for group in span.chunk_by(|a, b| a.edge == b.edge) {
                    let edge = group[0].edge as usize;
                    let e = &edges[edge];
                    let spatial = spatial_sides[edge];
                    let jump = if spatial[0] || spatial[1] {
                        let a = field.delta(e.faces[0], pixel);
                        let b = field.delta(e.faces[1], pixel);
                        std::array::from_fn(|k| e.jump[k] + a[k] - b[k])
                    } else {
                        e.jump
                    };
                    let contrast = if inside && (spatial[0] || spatial[1]) {
                        let id = contrasts.len();
                        contrasts.push(std::array::from_fn(|k| jump[k % 3] - if k < 3 { 0. } else { jump[3] }));
                        id
                    } else { edge };
                    let mut dirs = [[0f32; 2]; 4];
                    for p in group {
                        let area = -p.normal[0];
                        let fraction = if inside { 1. - p.mid } else { 1. };
                        for k in 0..4 {
                            predicted[k] += area * jump[k] * fraction;
                            scan[k] += area * e.jump[k];
                        }
                        if area != 0. {
                            for (side, use_field) in spatial.into_iter().enumerate() {
                                if !use_field { continue; }
                                let face = e.faces[side];
                                if last_spatial_event[face as usize] <= x as i32 {
                                    // This pixel already got the partial crossing contribution.
                                    // The closed region has no area in the later cells of this row.
                                    spatial_area.remove(&face);
                                    continue;
                                }
                                let sign = if side == 0 { 1. } else { -1. };
                                let now = spatial_area.get(&face).copied().unwrap_or_default() + sign * f64::from(area);
                                if now == 0. { spatial_area.remove(&face); }
                                else { spatial_area.insert(face, now); }
                            }
                        }
                        if inside {
                            let t = p.parameter;
                            let u = 1. - t;
                            let basis = if e.curve == LINE {
                                [u, 0., 0., t]
                            } else {
                                [u * u * u, 3. * t * u * u, 3. * t * t * u, t * t * t]
                            };
                            for k in 0..4 {
                                for j in 0..2 {
                                    dirs[k][j] += p.normal[j] * basis[k];
                                }
                            }
                        }
                    }
                    for (k, dir) in dirs.into_iter().enumerate() {
                        if dir == [0., 0.] {
                            continue;
                        }
                        let site = match k {
                            0 => sites[e.ends[0]],
                            3 => sites[e.ends[1]],
                            _ => handles + e.curve * 2 + k - 1,
                        };
                        terms.push(CoordinateTerm {
                            site,
                            contrast,
                            direction: dir,
                        });
                    }
                }
            }
            let off = 4 * (y * source.width + x);
            let goal = mattes(std::array::from_fn(|k| source.bgra[off + k] as f32));
            let base = mattes(predicted);
            let residual = std::array::from_fn(|k| goal[k] - base[k].clamp(0., 255.));
            loss += residual.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>();
            if start != terms.len() {
                pixels.push(CoveragePixel {
                    from: start,
                    to: terms.len(),
                    residual,
                });
            }
        }
    }
    if diagnose {
        eprintln!("coarse-paint-scan active={max_active} past_last_crossing={past_last}");
    }
    Some(Linearization {
        pixels,
        terms,
        contrasts,
        loss,
    })
}

// Interior contour samples have no coverage derivative. Keep only fitted knots
// in the iterative solve, in original node order to preserve reduction order.
fn knot_sites(g: &FittedGeometry, ends: &[[usize; 2]]) -> (Vec<usize>, Vec<usize>) {
    let mut sites = vec![usize::MAX; g.nodes.len()];
    for edge in g.regions.iter().flat_map(|region| &region.edges) {
        sites[edge[3] as usize] = 0;
        sites[edge[4] as usize] = 0;
    }
    for &[a, b] in ends {
        sites[a] = 0;
        sites[b] = 0;
    }
    let mut nodes = Vec::new();
    for (node, site) in sites.iter_mut().enumerate() {
        if *site == 0 {
            *site = nodes.len();
            nodes.push(node);
        }
    }
    (sites, nodes)
}

const MIN_COORDINATE_MOVE: f64 = 0.005;
pub(crate) const MAX_COORDINATE_MOVE: f64 = 0.5;
/// Outer linearize-and-solve passes of the coverage fit.
pub(crate) const FIT_PASSES: usize = 8;

fn fit_coordinates(
    g: &mut FittedGeometry,
    src: &OwnedImage,
    field: &PaintField<'_>,
    cancel: &AtomicBool,
) -> Option<()> {
    let ends = cubic_endpoints(g)?;
    let (sites, active) = knot_sites(g, &ends);
    let handles = active.len();
    let count = handles + 2 * g.cubics.len();
    let mut fixed = vec![[false; 2]; count];
    for (i, &id) in active.iter().enumerate() {
        let n = &g.nodes[id];
        fixed[i] = [
            n.x == 0. || n.x == src.width as f64,
            n.y == 0. || n.y == src.height as f64,
        ];
    }
    let knots: Vec<_> = active.iter().map(|&id| [g.nodes[id].x, g.nodes[id].y]).collect();
    let original: Vec<_> = g.cubics.iter().map(|c| c.points).collect();
    let assign = |g: &mut FittedGeometry, d: &[[f64; 2]]| {
        for ((&id, p), v) in active.iter().zip(&knots).zip(d) {
            let n = &mut g.nodes[id];
            n.x = p[0] + v[0];
            n.y = p[1] + v[1];
        }
        for (i, c) in g.cubics.iter_mut().enumerate() {
            let sites = [
                sites[ends[i][0]],
                knots.len() + 2 * i,
                knots.len() + 2 * i + 1,
                sites[ends[i][1]],
            ];
            for k in 0..8 {
                c.points[k] = original[i][k] + d[sites[k / 2]][k % 2];
            }
        }
    };
    // Solve the linearized two-matte least-squares system using a diagonal
    // preconditioner. The prior is the inverse variance of a uniform pixel
    // displacement, scaled by the initial residual and quantization noise.
    let mut old = vec![[0.; 2]; count];
    let mut model = linearize(g, src, field, &sites, handles, cancel)?;
    let prior = 12. * (model.loss / (6 * src.width * src.height) as f64 + 1. / 12.);
    let mut objective = model.loss;
    let dot = |a: &[[f64; 2]], b: &[[f64; 2]]| {
        a.iter()
            .zip(b)
            .map(|(a, b)| a[0] * b[0] + a[1] * b[1])
            .sum::<f64>()
    };
    for _ in 0..FIT_PASSES {
        let mut rhs: Vec<_> = old.iter().map(|d| [-prior * d[0], -prior * d[1]]).collect();
        let mut diagonal = vec![[prior; 2]; count];
        let contrast_norms: Vec<f64> = model
            .contrasts
            .iter()
            .map(|color| color.iter().map(|&v| f64::from(v).powi(2)).sum())
            .collect();
        // A single edge supplies one color direction, however many control points
        // influence this pixel. Factor the color out of its normal equation.
        let variance_norms:Vec<f64>=model.contrasts.iter().map(|v|{
            let c=v.map(f64::from);let w=c[3]+c[4]+c[5];
            (w*w+(0..3).map(|k|(c[k]+c[k+3]).powi(2)).sum::<f64>())/3.
        }).collect();
        for px in &model.pixels {
            let terms = &model.terms[px.from..px.to];
            for group in terms.chunk_by(|a, b| a.contrast == b.contrast) {
                let contrast = group[0].contrast;
                let color = model.contrasts[contrast];
                let residual: f64 = (0..6)
                    .map(|k| f64::from(color[k]) * f64::from(px.residual[k]))
                    .sum();
                let norm = contrast_norms[contrast];
                for s in group {
                    for k in 0..2 {
                        if !fixed[s.site][k] {
                            let j = f64::from(s.direction[k]);
                            rhs[s.site][k] += j * residual;
                            diagonal[s.site][k] += j * j * norm;
                        }
                    }
                }
            }
        }

        let precondition = |v: &[[f64; 2]]| {
            v.iter()
                .zip(&diagonal)
                .map(|(x, h)| [x[0] / h[0], x[1] / h[1]])
                .collect::<Vec<_>>()
        };
        let mut r = rhs;
        let mut p = precondition(&r);
        let mut rz = dot(&r, &p);
        // The line search below moves each coordinate at most half a pixel, so
        // only the direction of large displacements matters. A rough solve finds
        // that direction; refining it further changes the accepted step little.
        let threshold = rz * 1e-2;
        let mut delta = vec![[0.; 2]; count];
        // One source BGRA sample is shared by both composited mattes.
        // For predictions separated by Jp, quantization changes their
        // squared-error difference by 2 * rounding_error dot Jp.
        let mut loss_uncertainty=0.;
        for _ in 0..32 {
            if rz <= threshold {
                break;
            }
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let mut ap: Vec<_> = p.iter().map(|x| [prior * x[0], prior * x[1]]).collect();
            let mut observed_variance=0.;
            for px in &model.pixels {
                let terms=&model.terms[px.from..px.to];
                // Linearization emits one contiguous contrast group per edge at this pixel.
                // Distinct groups have distinct IDs, so matching ends imply a single group.
                let edge=terms[0].contrast;
                if edge==terms[terms.len()-1].contrast {
                    let amount:f64=terms.iter().map(|s|f64::from(s.direction[0])*p[s.site][0]+f64::from(s.direction[1])*p[s.site][1]).sum();
                    let force=amount*contrast_norms[edge];
                    observed_variance+=amount*amount*variance_norms[edge];
                    for s in terms {for k in 0..2 {if !fixed[s.site][k]{ap[s.site][k]+=f64::from(s.direction[k])*force;}}}
                    continue;
                }
                let mut shift = [0.; 6];
                for s in &model.terms[px.from..px.to] {
                    let amount = f64::from(s.direction[0]) * p[s.site][0]
                        + f64::from(s.direction[1]) * p[s.site][1];
                    for (v, c) in shift.iter_mut().zip(model.contrasts[s.contrast]) {
                        *v += amount * f64::from(c);
                    }
                }
                let white_alpha=shift[3]+shift[4]+shift[5];
                observed_variance += (white_alpha*white_alpha+(0..3).map(|c|(shift[c]+shift[c+3]).powi(2)).sum::<f64>())/3.;
                for group in terms.chunk_by(|a, b| a.contrast == b.contrast) {
                    let force: f64 = shift
                        .iter()
                        .zip(model.contrasts[group[0].contrast])
                        .map(|(v, c)| v * f64::from(c))
                        .sum();
                    for s in group {
                        for k in 0..2 {
                            if !fixed[s.site][k] {
                                ap[s.site][k] += f64::from(s.direction[k]) * force;
                            }
                        }
                    }
                }
            }
            let alpha = rz / dot(&p, &ap);
            for i in 0..count {
                for k in 0..2 {
                    delta[i][k] += alpha * p[i][k];
                    r[i][k] -= alpha * ap[i][k];
                }
            }
            let sd=alpha.abs()*observed_variance.sqrt();
            // The triangle inequality also bounds the uncertainty of the
            // accumulated step, including correlation between directions.
            loss_uncertainty+=sd;
            if alpha * rz <= sd {
                break;
            }
            let z = precondition(&r);
            let next = dot(&r, &z);
            for i in 0..count {
                for k in 0..2 {
                    p[i][k] = z[i][k] + (next / rz) * p[i][k];
                }
            }
            rz = next;
        }
        let peak = delta.iter().flatten().map(|x| x.abs()).fold(0., f64::max);
        if peak < MIN_COORDINATE_MOVE {
            break;
        }
        // The coverage model is linear only within about half a pixel. Clamp
        // each coordinate's move to that range on its own, so a few weakly
        // constrained points with large solutions do not shrink every other
        // point's step.
        let mut step = 1.;
        let mut accepted = false;
        let previous_objective = objective;
        while (step * peak).min(MAX_COORDINATE_MOVE) >= MIN_COORDINATE_MOVE {
            let reach = |d: f64| (step * d).clamp(-MAX_COORDINATE_MOVE, MAX_COORDINATE_MOVE);
            let proposed: Vec<_> = old
                .iter()
                .zip(&delta)
                .map(|(v, d)| [v[0] + reach(d[0]), v[1] + reach(d[1])])
                .collect();
            assign(g, &proposed);
            let new_model = linearize(g, src, field, &sites, handles, cancel)?;
            let loss = new_model.loss + prior * dot(&proposed, &proposed);
            // Accept against the integrated image and displacement cost.
            if loss < objective {
                model = new_model;
                objective = loss;
                old = proposed;
                accepted = true;
                break;
            }
            step *= 0.5;
        }
        if !accepted {
            assign(g, &old);
            break;
        }
        if previous_objective - objective <= step * loss_uncertainty {
            break;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contour_fitting::{Cubic, FitRegion};
    use crate::fitting::FitNode;

    #[test]
    fn reversed_shared_span_uses_graph_knots_even_when_coverage_is_rejected() {
        let nodes = [(0., 2.), (1., 1.), (2., 2.), (2., 4.)].map(|(x, y)| FitNode {
            x,
            y,
            kind: 0,
            cubic: -1,
        });
        let points = [2., 2_f64.next_up(), 2., 1., 1., 1., 0., 2_f64.next_down()];
        let region = FitRegion {
            bgra: [0; 4],
            pixel_count: 1,
            color_index: 0,
            parent: -1,
            contour: vec![0, 1, 2, 3],
            boundary: vec![],
            edges: vec![[0, 2, -1, 0, 2, 0, 2]],
        };
        let mut geometry = FittedGeometry {
            layers: None,
            cubic_storage_slots: 1,
            cubics: vec![Cubic { index: 0, points }],
            nodes: nodes.into(),
            regions: vec![region],
        };
        let mut baseline = [points];
        assert_eq!(knot_sites(&geometry, &cubic_endpoints(&geometry).unwrap()), (vec![0, usize::MAX, 1, usize::MAX], vec![0, 2]));
        interpolate_short_spans(&mut geometry, &mut baseline);
        for p in [baseline[0], geometry.cubics[0].points] {
            assert_eq!([p[0], p[1], p[6], p[7]], [2., 2., 0., 2.]);
        }
        assert_eq!(baseline[0][2..6], points[2..6]);
    }
}

/// Sparse signed area of each material in the finished shared partition.
pub(crate) fn material_areas(g: &FittedGeometry, w: usize, h: usize) -> Vec<Vec<(usize, f32)>> {
    let tags: Vec<_> = (0..g.regions.len()).map(|i| [i as f32 + 1., 0., 0., 0.]).collect();
    let field = PaintField { colors: &tags, paints: &RegionPaints::new() };
    let (rows, edges) = pieces(g, &field, h, &AtomicBool::new(false)).unwrap();
    let mut events = vec![Vec::<(usize, i32, f32, f32)>::new(); g.regions.len()];
    for (y, row) in rows.into_iter().enumerate() {
        for p in row {
            if p.normal[0] == 0. { continue }
            let faces = edges[p.edge as usize].faces;
            for (region, dy) in [(faces[0], -p.normal[0]), (faces[1], p.normal[0])] {
                if region >= 0 {
                    events[region as usize].push((y, p.x, dy, dy * (1. - p.mid)));
                }
            }
        }
    }
    events.into_iter().map(|mut edges| {
        edges.sort_by_key(|&(y, x, _, _)| (y, x));
        let mut samples = vec![];
        for row in edges.chunk_by(|a,b| a.0 == b.0) {
            let y = row[0].0;
            let mut scan = 0_f64;
            let mut start = 0;
            let mut add = |x: i32, coverage: f64| {
                if (0..w as i32).contains(&x) && coverage >= 0.5 / 255. {
                    samples.push((y * w + x as usize, coverage.min(1.) as f32))
                }
            };
            for cell in row.chunk_by(|a,b| a.1 == b.1) {
                let x = cell[0].1;
                if scan >= 0.5 / 255. {
                    for i in start.max(0)..x.min(w as i32) { add(i, scan); }
                }
                add(x, scan + cell.iter().map(|p| f64::from(p.3)).sum::<f64>());
                scan += cell.iter().map(|p| f64::from(p.2)).sum::<f64>();
                start = x + 1;
            }
        }
        samples
    }).collect()
}
#[cfg(test)]
mod material_area_tests {
    use super::*;
    use crate::contour_fitting::FitRegion;
    use crate::fitting::FitNode;

    #[test]
    fn adjacent_materials_share_fractional_coverage() {
        let nodes = [(0.,0.),(1.25,0.),(3.,0.),(3.,2.),(1.25,2.),(0.,2.)]
            .map(|(x,y)|FitNode{x,y,kind:0,cubic:-1});
        let region=|contour:[usize;4],neighbors:[i64;4]| FitRegion {
            bgra:[255;4],pixel_count:3,color_index:0,parent:-1,contour:contour.to_vec(),boundary:vec![],
            edges:(0..4).map(|i|[i as i64,0,neighbors[i],contour[i] as i64,contour[(i+1)%4] as i64,i as i64,((i+1)%4) as i64]).collect(),
        };
        let g=FittedGeometry { layers: None, cubic_storage_slots:0,cubics:vec![],nodes:nodes.into(),
            regions:vec![region([0,1,4,5],[-1,1,-1,-1]),region([1,2,3,4],[-1,-1,-1,0])]};
        let a=material_areas(&g,3,2);
        assert_eq!(a[0],[(0,1.),(1,0.25),(3,1.),(4,0.25)]);
        assert_eq!(a[1],[(1,0.75),(2,1.),(4,0.75),(5,1.)]);
    }
    #[test]
    fn spatial_paint_predicts_the_same_mixed_pixels_as_its_boundary_contrast() {
        use crate::region_gradient::{GradientGeometry, RegionPaint};

        let nodes = [(0.,0.),(1.25,0.),(3.,0.),(0.,2.),(1.25,2.),(3.,2.)]
            .map(|(x,y)|FitNode{x,y,kind:0,cubic:-1});
        let region = |contour: [usize; 4], neighbors: [i64; 4]| FitRegion {
            bgra: [255;4], pixel_count: 1, color_index: 0, parent: -1,
            contour: contour.to_vec(), boundary: vec![],
            edges: (0..4).map(|i| [i as i64,0,neighbors[i],contour[i] as i64,contour[(i+1)%4] as i64,i as i64,((i+1)%4) as i64]).collect(),
        };
        let geometry = FittedGeometry {
            layers: None, cubic_storage_slots: 0, cubics: vec![], nodes: nodes.into(),
            regions: vec![region([0,1,4,3],[-1,1,-1,-1]), region([1,2,5,4],[-1,-1,-1,0])],
        };
        // Equal flat colors must not hide an interface with different local paints.
        let colors = [[140., 120., 100., 255.]; 2];
        let paints = RegionPaints::from([(0, RegionPaint {
            geometry: GradientGeometry::Linear { ends: [[0.5, 0.],[2.5, 0.]] },
            colors: [[20,40,60],[100,120,140]], middle: None,
        })]);
        let field = PaintField { colors: &colors, paints: &paints };
        let row: [u8; 12] = [60,40,20,255,130,110,90,255,140,120,100,255];
        let source = OwnedImage { width: 3, height: 2, bgra: row.repeat(2) };
        let sites = (0..6).collect::<Vec<_>>();
        let model = linearize(&geometry, &source, &field, &sites, 6, &AtomicBool::new(false)).unwrap();
        assert_eq!(model.loss, 0.);
        assert!(model.contrasts.contains(&[-40.; 6]) || model.contrasts.contains(&[40.; 6]));
    }

}
