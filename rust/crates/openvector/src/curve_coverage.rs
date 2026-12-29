//! Fit shared contour points to the source pixel coverage on white and black.
//! A frame constraint and topology checks preserve the partition.
use crate::{contour_fitting::FittedGeometry, image_resize::OwnedImage};
use std::{
    collections::HashSet,
    sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};
type Point = [f64; 2];
type Color = [f32; 4];
const LINE: usize = usize::MAX;

#[path = "curve_source_split.rs"]
mod source_split;
#[path = "curve_source_model.rs"]
mod source_model;
#[path = "curve-continuity.rs"]
mod continuity;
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
// Only the pixel boundary walk decides how much of a line belongs
// to each cell. The region and surface fits use the same cuts.
pub(super) fn visit_cells(a: Point, b: Point, mut visit: impl FnMut(f64, i32, f64, f64)) {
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
        if hi > lo {
            visit(x, y, mid, hi - lo);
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
// Split each flattened edge at pixel boundaries. Its signed dy integrates
// coverage; its normal measures the change in coverage when a handle moves.
fn trace_line(rows: &mut [Vec<Piece>], edge: usize, a: Point, b: Point, t0: f64, t1: f64) {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    visit_cells(a, b, |x, y, mid, extent| {
        if y >= 0 && (y as usize) < rows.len() {
            let t = t0 + (t1 - t0) * mid;

            rows[y as usize].push(Piece {
                x: x.floor() as i32,
                edge: edge as u32,
                mid: (x - x.floor()) as f32,
                normal: [(dy * extent) as f32, (-dx * extent) as f32],
                parameter: t as f32,
            });
        }
    });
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

/// Do `count` independent pieces of work on the available threads. Results keep their order.
pub(crate) fn in_order<T: Send>(count: usize, work: impl Fn(usize) -> T + Sync + Send) -> Vec<T> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use rayon::prelude::*;
        (0..count).into_par_iter().map(work).collect()
    }
    #[cfg(target_arch = "wasm32")]
    (0..count).map(work).collect()
}

/// How many parts to cut a large job into. No sum may depend on it.
fn shares() -> usize {
    #[cfg(not(target_arch = "wasm32"))]
    return 4 * rayon::current_num_threads();
    #[cfg(target_arch = "wasm32")]
    1
}

/// The pieces of all edges by pixel row. Each part holds the edges that follow those of the
/// part before.
struct Rows(Vec<Vec<Vec<Piece>>>);

impl Rows {
    fn row(&self, y: usize) -> Vec<Piece> {
        self.0.iter().flat_map(|part| &part[y]).copied().collect()
    }
}

/// Each line or shared cubic in its forward orientation, exactly once.
/// Even an invisible seam needs to follow its ends when an outline moves.
fn boundaries(g: &FittedGeometry, field: &PaintField<'_>) -> Vec<Edge> {
    let mut edges = vec![];
    let mut slots = cubic_slots(g);
    let mut lines = HashSet::new();
    for (i, r) in g.regions.iter().enumerate() {
        for e in &r.edges {
            let j = e[2];
            let other = if j < 0 { [0.; 4] } else { field.colors[j as usize] };
            let mut jump: Color = std::array::from_fn(|k| field.colors[i][k] - other[k]);
            if e[1] == 0 {
                let (a, b) = (e[3] as usize, e[4] as usize);
                if !lines.insert((a.min(b), a.max(b))) {
                    continue;
                }
                edges.push(Edge { jump, faces: [i as i32, j as i32], curve: LINE, ends: [a, b] });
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
            }
        }
    }
    edges
}

fn pieces(
    g: &FittedGeometry,
    field: &PaintField<'_>,
    height: usize,
    cancel: &AtomicBool,
) -> Option<(Rows, Vec<Edge>)> {
    let mut edges = boundaries(g, field);
    edges.retain(|e| e.jump != [0.; 4] || e.faces.iter().any(|&i| field.has(i)));
    let size = edges.len().div_ceil(shares()).max(1);
    let parts = in_order(edges.len().div_ceil(size), |part| {
        let mut rows = vec![Vec::new(); height];
        for (id, edge) in edges.iter().enumerate().skip(part * size).take(size) {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            if edge.curve == LINE {
                let [a, b] = edge.ends.map(|id| [g.nodes[id].x, g.nodes[id].y]);
                trace_line(&mut rows, id, a, b, 0., 1.);
                continue;
            }
            let p = &g.cubics[edge.curve].points;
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
        rows
    });
    (!cancel.load(Ordering::Relaxed)).then_some((Rows(parts), edges))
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

#[derive(Clone, Copy)]
pub(super) enum JpegFit<'a> {
    Flat(Option<&'a crate::jpeg_input::shading::Evidence>),
    Shaded(&'a crate::jpeg_input::shading::Evidence),
}

pub(super) struct SourceHints<'a> {
    pub labels: Option<&'a [i32]>,
    pub jpeg: Option<JpegFit<'a>>,
}

pub(super) fn refine(
    g: &mut FittedGeometry,
    source: &OwnedImage,
    straight: &[[u8; 4]],
    paints: &RegionPaints,
    reference: &[f32],
    hints: SourceHints<'_>,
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
    if let Some(labels) = hints.labels {
        let (subdivided, proposals) = source_model::proposals(g, source, labels, &field, reference, cancel)?;
        if !proposals.is_empty() {
            source_split::publish_splits(&mut baseline, &subdivided)?;
            source_split::publish_splits(g, &proposals)?;
            crate::curve_topology::restrict_coordinates(&baseline, g, cancel)?;
        }
    }
    // The first fit shows which corners the source holds. It also bends curves toward the
    // renderer's edge errors, so the fit that keeps the other knots smooth starts over.
    let start = g.clone();
    let opening = fit_coordinates(g, source, &field, None, cancel)?;
    let flat = matches!(hints.jpeg, Some(JpegFit::Flat(_)));
    let smooth = smooth_joins(g, source, flat)?;
    if !smooth.is_empty() {
        *g = start;
        fit_coordinates(g, source, &field, Some((&smooth, opening)), cancel)?;
    }
    if let Some(JpegFit::Shaded(jpeg) | JpegFit::Flat(Some(jpeg))) = hints.jpeg {
        let mut held = vec![false; g.nodes.len()];
        // A tangent spanning several marks would join them into one stroke.
        // Leave those edges at the positions measured by the coverage fit.
        let printed = |i: usize| {
            let p = &g.nodes[i];
            jpeg.alternating_near(p.x as usize, p.y as usize, continuity::ARM as usize)
        };
        let mut pieces = Vec::new();
        for edge in boundaries(g, &field) {
            if edge.faces.iter().any(|&f| f < 0) || flat && edge.curve == LINE || edge.ends.into_iter().any(printed) {
                for n in edge.ends { held[n] = true; }
            } else {
                let [b, green, r, _] = edge.jump.map(f64::from);
                pieces.push(continuity::Piece {
                    curve: (edge.curve != LINE).then_some(edge.curve),
                    ends: edge.ends,
                    contrast: jpeg.edge_contrast([r, green, b]),
                });
            }
        }
        continuity::follow(g, &mut baseline, &pieces, &|n| held[n], flat, cancel)?;
    }
    crate::curve_topology::damp_coordinates(&baseline, g, MIN_COORDINATE_MOVE, cancel)?;
    crate::curve_topology::repair_crossings(g, reference, cancel)?;
    (!cancel.load(Ordering::Relaxed)).then_some(())
}

struct CoordinateTerm {
    site: u32,
    direction: [f32; 2],
}
/// The terms of one edge at one pixel. They share a change in color.
struct EdgeTerms {
    from: u32,
    to: u32,
    contrast: [f32; 6],
    /// Squared length of the contrast.
    norm: f64,
    /// Variance of the contrast's part in the loss when source bytes are rounded.
    variance: f64,
}
struct CoveragePixel {
    from: u32,
    to: u32,
    residual: [f32; 6],
}
/// The coverage model of some neighboring pixel rows.
#[derive(Default)]
struct Band {
    pixels: Vec<CoveragePixel>,
    edges: Vec<EdgeTerms>,
    terms: Vec<CoordinateTerm>,
}
impl Band {
    #[inline(always)]
    fn edges(&self, px: &CoveragePixel) -> &[EdgeTerms] {
        &self.edges[px.from as usize..px.to as usize]
    }
    #[inline(always)]
    fn terms(&self, edge: &EdgeTerms) -> &[CoordinateTerm] {
        &self.terms[edge.from as usize..edge.to as usize]
    }
}
struct Linearization {
    bands: Vec<Band>,
    /// The band that has all terms of a site, or `SEVERAL`.
    owner: Vec<AtomicU32>,
    loss: f64,
}
const NO_BAND: u32 = u32::MAX;
const SEVERAL: u32 = u32::MAX - 1;

/// Sums for each coordinate of each site. Bands add to them side by side, but only one band
/// to each, so the atomic cells need no locked steps.
struct Sums<'a> {
    cells: Vec<[AtomicU64; 2]>,
    fixed: &'a [[bool; 2]],
}
impl<'a> Sums<'a> {
    fn new(start: impl Iterator<Item = [f64; 2]>, fixed: &'a [[bool; 2]]) -> Self {
        Self { cells: start.map(|[x, y]| [AtomicU64::new(x.to_bits()), AtomicU64::new(y.to_bits())]).collect(), fixed }
    }
    #[inline(always)]
    fn add(&self, site: usize, gain: [f64; 2]) {
        for k in 0..2 {
            if !self.fixed[site][k] {
                let cell = &self.cells[site][k];
                cell.store((f64::from_bits(cell.load(Ordering::Relaxed)) + gain[k]).to_bits(), Ordering::Relaxed);
            }
        }
    }
    fn into_values(self) -> Vec<[f64; 2]> {
        let value = |cell: AtomicU64| f64::from_bits(cell.into_inner());
        self.cells.into_iter().map(|[x, y]| [value(x), value(y)]).collect()
    }
}

impl Linearization {
    /// Let `visit` give each pixel's parts to its sites, on top of `sums`, and add up what it
    /// returns.
    ///
    /// The bands run side by side, yet every sum adds its parts in pixel order, so the result
    /// has the same bits for any number of bands.
    fn spread(
        &self,
        sums: Sums<'_>,
        visit: impl Fn(&Band, &CoveragePixel, &mut Give<'_>) -> f64 + Sync + Send,
    ) -> (Vec<[f64; 2]>, f64) {
        let parts = in_order(self.bands.len(), |index| {
            let band = &self.bands[index];
            // Sites of several bands have to wait for the bands above.
            let mut give = Give { sums: &sums, owner: &self.owner, band: index as u32, later: Vec::new() };
            let found: Vec<f64> = band.pixels.iter().map(|px| visit(band, px, &mut give)).collect();
            (give.later, found)
        });
        let mut total = 0.;
        for (later, found) in parts {
            for (site, gain) in later {
                sums.add(site as usize, gain);
            }
            for value in found {
                total += value;
            }
        }
        (sums.into_values(), total)
    }
}

/// Where one band puts its parts.
struct Give<'a> {
    sums: &'a Sums<'a>,
    owner: &'a [AtomicU32],
    band: u32,
    later: Vec<(u32, [f64; 2])>,
}
impl Give<'_> {
    #[inline(always)]
    fn add(&mut self, term: &CoordinateTerm, gain: impl Fn(f64) -> f64) {
        // `map` on arrays is not always inlined, and this runs for every term.
        let gain = [gain(f64::from(term.direction[0])), gain(f64::from(term.direction[1]))];
        if self.owner[term.site as usize].load(Ordering::Relaxed) == self.band {
            self.sums.add(term.site as usize, gain);
        } else {
            self.later.push((term.site, gain));
        }
    }
}

/// Which coordinates of which sites the fit may move.
struct Sites<'a> {
    /// The site of each node.
    nodes: &'a [usize],
    /// The first site of a handle. Each curve has two.
    handles: usize,
    fixed: &'a [[bool; 2]],
}

fn linearize(
    geometry: &FittedGeometry,
    source: &OwnedImage,
    field: &PaintField<'_>,
    sites: &Sites<'_>,
    cancel: &AtomicBool,
) -> Option<Linearization> {
    let (rows, edges) = pieces(geometry, field, source.height, cancel)?;
    let size = source.height.div_ceil(shares()).max(1);
    let owner: Vec<_> = sites.fixed.iter().map(|_| AtomicU32::new(NO_BAND)).collect();
    let parts = in_order(source.height.div_ceil(size), |band| {
        linearize_band(&rows, &edges, band, size, &owner, source, field, sites, cancel)
    });
    let mut bands = Vec::with_capacity(parts.len());
    let mut loss = 0.;
    for part in parts {
        let (band, errors) = part?;
        for error in errors {
            loss += error;
        }
        bands.push(band);
    }
    Some(Linearization { bands, owner, loss })
}

/// The model of one band of `size` rows, and the squared error of each of its pixels.
#[allow(clippy::too_many_arguments)]
fn linearize_band(
    rows: &Rows,
    edges: &[Edge],
    index: usize,
    size: usize,
    owner: &[AtomicU32],
    source: &OwnedImage,
    field: &PaintField<'_>,
    sites: &Sites<'_>,
    cancel: &AtomicBool,
) -> Option<(Band, Vec<f64>)> {
    let band = index * size..((index + 1) * size).min(source.height);
    let mut model = Band::default();
    let mut errors = Vec::with_capacity(band.len() * source.width);
    let mut last_spatial_event = if field.paints.is_empty() { Vec::new() } else { vec![0i32; field.colors.len()] };
    for y in band {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let mut row = rows.row(y);
        row.sort_unstable_by_key(|p| (p.x, p.edge));
        if !last_spatial_event.is_empty() {
            for p in &row {
                if p.normal[0] == 0. { continue; }
                for face in edges[p.edge as usize].faces {
                    if field.has(face) {
                        last_spatial_event[face as usize] = p.x;
                    }
                }
            }
        }
        let mut spans = row.chunk_by(|a, b| a.x == b.x).peekable();
        let mut scan = [0f32; 4];
        let mut spatial_area = std::collections::BTreeMap::<i32, f64>::new();
        for x in 0..source.width {
            let start = model.edges.len();
            let pixel = [x as f64 + 0.5, y as f64 + 0.5];
            let mut predicted = scan;
            for (&face, &area) in &spatial_area {
                let delta = field.delta(face, pixel);
                for k in 0..3 {
                    predicted[k] += delta[k] * area as f32;
                }
            }
            while let Some(span) = spans.next_if(|s| s[0].x <= x as i32) {
                let inside = span[0].x == x as i32;
                for group in span.chunk_by(|a, b| a.edge == b.edge) {
                    let e = &edges[group[0].edge as usize];
                    let spatial = e.faces.map(|face| field.has(face));
                    let jump = if spatial[0] || spatial[1] {
                        let a = field.delta(e.faces[0], pixel);
                        let b = field.delta(e.faces[1], pixel);
                        std::array::from_fn(|k| e.jump[k] + a[k] - b[k])
                    } else {
                        e.jump
                    };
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
                    let from = model.terms.len();
                    for (k, direction) in dirs.into_iter().enumerate() {
                        if direction == [0., 0.] {
                            continue;
                        }
                        let id = match k {
                            0 => sites.nodes[e.ends[0]],
                            3 => sites.nodes[e.ends[1]],
                            _ => sites.handles + e.curve * 2 + k - 1,
                        };
                        let first = owner[id].compare_exchange(NO_BAND, index as u32, Ordering::Relaxed, Ordering::Relaxed);
                        if first.is_err_and(|other| other != index as u32) {
                            owner[id].store(SEVERAL, Ordering::Relaxed);
                        }
                        model.terms.push(CoordinateTerm { site: id as u32, direction });
                    }
                    if from < model.terms.len() {
                        let contrast: [f32; 6] = std::array::from_fn(|k| jump[k % 3] - if k < 3 { 0. } else { jump[3] });
                        let c = contrast.map(f64::from);
                        let w = c[3] + c[4] + c[5];
                        model.edges.push(EdgeTerms {
                            from: from as u32,
                            to: model.terms.len() as u32,
                            contrast,
                            norm: c.iter().map(|v| v.powi(2)).sum(),
                            variance: (w * w + (0..3).map(|k| (c[k] + c[k + 3]).powi(2)).sum::<f64>()) / 3.,
                        });
                    }
                }
            }
            let off = 4 * (y * source.width + x);
            let goal = mattes(std::array::from_fn(|k| source.bgra[off + k] as f32));
            let base = mattes(predicted);
            let residual = std::array::from_fn(|k| goal[k] - base[k].clamp(0., 255.));
            errors.push(residual.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>());
            if start != model.edges.len() {
                model.pixels.push(CoveragePixel { from: start as u32, to: model.edges.len() as u32, residual });
            }
        }
    }
    Some((model, errors))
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

/// Two curves of one outline that meet at a knot and share a direction there.
struct Join {
    /// The knot, then the handle on either side of it. No other join uses these sites.
    sites: [usize; 3],
    /// The way from the first handle to the second, as a unit vector.
    along: Point,
    /// Change of the corner's height per unit move of each site.
    slope: [Point; 3],
}

impl Join {
    /// The part of a move that changes the height, in the metric of `diagonal`.
    fn lift(&self, moves: &[[f64; 2]], diagonal: &[[f64; 2]]) -> f64 {
        let (mut change, mut give) = (0., 0.);
        for (&site, d) in self.sites.iter().zip(&self.slope) {
            for k in 0..2 {
                change += d[k] * moves[site][k];
                give += d[k] * d[k] / diagonal[site][k];
            }
        }
        change / give
    }

    /// Change the height by `amount * give`, moving most what the pixels hold least.
    fn shift(&self, moves: &mut [[f64; 2]], diagonal: &[[f64; 2]], amount: f64) {
        for (&site, d) in self.sites.iter().zip(&self.slope) {
            for k in 0..2 {
                moves[site][k] += amount * d[k] / diagonal[site][k];
            }
        }
    }
}

/// How far the knot lies from the line through its two handles, and the change of that
/// distance when the knot and the handles move.
fn corner_height([knot, a, b]: [Point; 3]) -> Option<(f64, [Point; 3])> {
    let (along, reach) = ([b[0] - a[0], b[1] - a[1]], [knot[0] - a[0], knot[1] - a[1]]);
    let length = vector_length(along[0], along[1]);
    if length == 0. {
        return None;
    }
    let normal = [-along[1] / length, along[0] / length];
    let share = (reach[0] * along[0] + reach[1] * along[1]) / (length * length);
    let height = normal[0] * reach[0] + normal[1] * reach[1];
    Some((height, [1., share - 1., -share].map(|w| normal.map(|n| w * n))))
}

/// How far from a knot, in pixels, a corner is told from a bend.
const CORNER_REACH: f64 = 4.;
/// Largest corner, in radians, that the errors of a renderer's edge pixels leave on a smooth
/// outline. Circles of 9 to 40 pixels radius, drawn by Chromium, stay below it at 99.6% of
/// their knots. Real corners of 25 degrees and more lie above it.
const SHALLOW_CORNER: f64 = 0.3;

const CORNER_STEPS: usize = 16;

/// Points at even distances along a curve, up to the requested reach or the curve's end.
fn walk(p: &[f64; 8], reach: f64) -> Vec<Point> {
    let mut points = Vec::with_capacity(CORNER_STEPS);
    let (mut last, mut length) = ([p[0], p[1]], 0.);
    for i in 1..=128 {
        let at = sample(p, f64::from(i) / 128.);
        let part = vector_length(at[0] - last[0], at[1] - last[1]);
        for step in points.len() + 1..=CORNER_STEPS {
            let left = step as f64 * reach / CORNER_STEPS as f64 - length;
            if part == 0. || left > part {
                break;
            }
            points.push([0, 1].map(|k| last[k] + (at[k] - last[k]) * left / part));
        }
        if points.len() == CORNER_STEPS {
            break;
        }
        length += part;
        last = at;
    }
    points
}

/// Angle between two curves sampled over `CORNER_REACH` from the same point. The handles cannot tell:
/// a very short one points anywhere. Halfway between the points at distance `s` along either
/// curve, a corner moves away from the knot in proportion to `s` and a bend in proportion to
/// its square, so fit both over the pixels around the knot.
fn corner_angle(reached: &[Vec<Point>; 2]) -> f64 {
    // Least squares for `offset + corner * s + bend * s * s`, with `s` centered on its mean.
    let count = reached[0].len().min(reached[1].len());
    if count < 3 {
        return 0.;
    }
    let mean = (count + 1) as f64 / 2.;
    let spread = ((count * count - 1) as f64) / 12.;
    let (mut line, mut bend) = ([0.; 2], [0.; 2]);
    let (mut line_norm, mut bend_norm) = (0., 0.);
    for (i, (a, b)) in reached[0].iter().zip(&reached[1]).enumerate() {
        let s = (i + 1) as f64 - mean;
        let square = s * s - spread;
        line_norm += s * s;
        bend_norm += square * square;
        for k in 0..2 {
            let middle = (a[k] + b[k]) / 2.;
            line[k] += s * middle;
            bend[k] += square * middle;
        }
    }
    // The slope at the knot itself, per pixel along the curves, is the sine of half the angle.
    let slope = [0, 1].map(|k| (line[k] / line_norm - 2. * mean * bend[k] / bend_norm) * CORNER_STEPS as f64 / CORNER_REACH);
    2. * libm::asin(vector_length(slope[0], slope[1]).min(1.))
}

/// JPEG noise can give the ends of a smooth outline different tangents.
/// At a straight-sided corner the midpoint keeps moving away from the knot.
/// A shallow corner where an arc meets a line can bend back within half a pixel.
fn flat_ink_continues(knot: Point, curves: &[[f64; 8]; 2], near: &[Vec<Point>; 2]) -> bool {
    if near.iter().any(|arm| arm.len() < CORNER_STEPS) {
        return false;
    }
    let offset = |i: usize| {
        let [a, b] = near.each_ref().map(|arm| arm[i]);
        vector_length(knot[0] - (a[0] + b[0]) * 0.5, knot[1] - (a[1] + b[1]) * 0.5)
    };
    if (0..CORNER_STEPS).any(|i| offset(i) > 0.5) {
        return false;
    }
    if offset(CORNER_STEPS - 1) < offset(CORNER_STEPS / 2 - 1) {
        return true;
    }
    // On a long straight side the error can span a whole JPEG block. Require one
    // line to fit both arms for two blocks each, including the knot itself.
    let far = curves.each_ref().map(|p| walk(p, 16.));
    if far.iter().any(|arm| arm.len() < CORNER_STEPS) {
        return false;
    }
    let [[x, y], [u, v]] = far.each_ref().map(|arm| arm[CORNER_STEPS - 1]);
    let (dx, dy) = (u - x, v - y);
    let limit = 0.5 * vector_length(dx, dy);
    limit > 0. && far.iter().flatten().chain([&knot]).all(|[a, b]| ((a - x) * dy - (b - y) * dx).abs() <= limit)
}

/// A knot, the two curve ends that meet there, each a curve and 0 for its start or 1, and the
/// direction from the first curve to the second.
type SmoothKnot = (usize, [[usize; 2]; 2], Point);

/// Curves are fitted one at a time, so an outline can turn where one ends and the next begins.
/// List the knots that have no more than a shallow corner. A corner marked before the fit counts
/// too: the mark is a guess from five points of the outline, and the pixels now show the angle.
/// Contacts of several regions and ends on the image border stay free.
fn smooth_joins(g: &FittedGeometry, src: &OwnedImage, flat_jpeg: bool) -> Option<Vec<SmoothKnot>> {
    let ends = cubic_endpoints(g)?;
    let mut met = vec![Vec::new(); g.nodes.len()];
    for (curve, &[a, b]) in ends.iter().enumerate() {
        met[a].push([curve, 0]);
        met[b].push([curve, 1]);
    }
    for edge in g.regions.iter().flat_map(|r| &r.edges).filter(|e| e[1] == 0) {
        // A straight edge has no handle to turn.
        met[edge[3] as usize].clear();
        met[edge[4] as usize].clear();
    }
    Some(g.nodes.iter().zip(met).enumerate().filter_map(|(id, (node, met))| {
        let [first, second] = met[..] else { return None; };
        if !matches!(node.kind, 4 | 5) || node.x == 0. || node.y == 0. || node.x == src.width as f64 || node.y == src.height as f64 {
            return None;
        }
        let curves = [first, second].map(|[curve, end]| {
            let p = g.cubics[curve].points;
            if end == 0 { p } else { crate::vector_output::reverse_cubic_points(&p) }
        });
        let reached = curves.each_ref().map(|p| walk(p, CORNER_REACH));
        let steps = reached[0].len().min(reached[1].len());
        let [from, to] = [reached[0].get(steps.wrapping_sub(1))?, reached[1].get(steps.wrapping_sub(1))?];
        let way = [to[0] - from[0], to[1] - from[1]];
        let length = vector_length(way[0], way[1]);
        if length == 0. {
            return None;
        }
        let smooth = corner_angle(&reached) <= SHALLOW_CORNER
            || flat_jpeg && flat_ink_continues([node.x, node.y], &curves, &reached);
        smooth.then(|| (id, [first, second], way.map(|v| v / length)))
    }).collect())
}

/// How firmly the pixels hold each coordinate where the fit starts.
struct Opening {
    prior: f64,
    diagonal: Vec<[f64; 2]>,
}

/// Move the curves to the source's pixel coverage. A second fit from the same start also gets
/// the knots to keep smooth, and what the first one returned.
fn fit_coordinates(
    g: &mut FittedGeometry,
    src: &OwnedImage,
    field: &PaintField<'_>,
    smooth: Option<(&[SmoothKnot], Opening)>,
    cancel: &AtomicBool,
) -> Option<Opening> {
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
    let places = Sites { nodes: &sites, handles, fixed: &fixed };
    let (smooth, mut opening) = smooth.map_or((&[][..], None), |(smooth, opening)| (smooth, Some(opening)));
    let mut joins: Vec<Join> = smooth.iter().map(|&(id, arms, along)| {
        let [a, b] = arms.map(|[curve, end]| handles + 2 * curve + end);
        Join { sites: [sites[id], a, b], along, slope: Default::default() }
    }).collect();
    // Along a straight outline a handle slides without changing a pixel. Weighed one coordinate
    // at a time, a join would then turn by sliding a handle past its curve's other end, so
    // give both coordinates of its points the same weight. That turns it across the outline.
    let turning = joins.iter().flat_map(|join| join.sites).collect::<Vec<_>>();
    let even_out = |diagonal: &mut [[f64; 2]]| {
        for &site in &turning {
            diagonal[site] = [diagonal[site][0].max(diagonal[site][1]); 2];
        }
    };
    // Put every joined knot on the line through its handles. The height is not quite linear
    // in the moves, so correct it a few times. This also refreshes the slopes.
    let straighten = |g: &mut FittedGeometry, joins: &mut [Join], moves: &mut [[f64; 2]], diagonal: &[[f64; 2]]| {
        for _ in 0..if joins.is_empty() { 0 } else { 4 } {
            assign(g, moves);
            for join in joins.iter_mut() {
                let mut at = join.sites.map(|site| {
                    if site < handles {
                        let n = &g.nodes[active[site]];
                        [n.x, n.y]
                    } else {
                        let (curve, k) = ((site - handles) / 2, (site - handles) % 2);
                        [g.cubics[curve].points[2 + 2 * k], g.cubics[curve].points[3 + 2 * k]]
                    }
                });
                // A handle must stay on its own side of the knot, far enough that rounding the
                // coordinates cannot turn it.
                for (side, sign) in [(1, -1.), (2, 1.)] {
                    let p = &g.cubics[(join.sites[side] - handles) / 2].points;
                    let least = (vector_length(p[6] - p[0], p[7] - p[1]) / 4.).min(1.);
                    let arm: f64 = (0..2).map(|k| sign * join.along[k] * (at[side][k] - at[0][k])).sum();
                    for k in 0..2 {
                        let push = sign * join.along[k] * (least - arm).max(0.);
                        at[side][k] += push;
                        moves[join.sites[side]][k] += push;
                    }
                }
                let (height, slope) = corner_height(at).unwrap_or_default();
                join.slope = slope;
                let give: f64 = join.sites.iter().zip(&slope)
                    .map(|(&s, d)| d[0] * d[0] / diagonal[s][0] + d[1] * d[1] / diagonal[s][1]).sum();
                if give > 0. {
                    join.shift(moves, diagonal, -height / give);
                }
            }
        }
        assign(g, moves);
    };
    if let Some(opening) = &mut opening {
        even_out(&mut opening.diagonal);
        straighten(g, &mut joins, &mut old, &opening.diagonal);
    }
    let mut model = linearize(g, src, field, &places, cancel)?;
    let prior = opening.as_ref().map_or_else(
        || 12. * (model.loss / (6 * src.width * src.height) as f64 + 1. / 12.),
        |opening| opening.prior,
    );
    let dot = |a: &[[f64; 2]], b: &[[f64; 2]]| {
        a.iter()
            .zip(b)
            .map(|(a, b)| a[0] * b[0] + a[1] * b[1])
            .sum::<f64>()
    };
    let mut objective = model.loss + prior * dot(&old, &old);
    for _ in 0..FIT_PASSES {
        // A single edge supplies one color direction, however many control points
        // influence this pixel. Factor the color out of its normal equation.
        let rhs = Sums::new(old.iter().map(|d| [-prior * d[0], -prior * d[1]]), &fixed);
        let (rhs, _) = model.spread(rhs, |band, px, give| {
            for edge in band.edges(px) {
                let residual: f64 = (0..6).map(|k| f64::from(edge.contrast[k]) * f64::from(px.residual[k])).sum();
                for term in band.terms(edge) {
                    give.add(term, |d| d * residual);
                }
            }
            0.
        });
        let diagonal = Sums::new((0..count).map(|_| [prior; 2]), &fixed);
        let (mut diagonal, _) = model.spread(diagonal, |band, px, give| {
            for edge in band.edges(px) {
                for term in band.terms(edge) {
                    give.add(term, |d| d * d * edge.norm);
                }
            }
            0.
        });
        if opening.is_none() {
            opening = Some(Opening { prior, diagonal: diagonal.clone() });
        }

        even_out(&mut diagonal);
        let precondition = |v: &[[f64; 2]]| {
            let mut moves: Vec<_> = v.iter().zip(&diagonal).map(|(x, h)| [x[0] / h[0], x[1] / h[1]]).collect();
            // Search only among moves that keep the joined knots smooth.
            for join in &joins {
                let lift = join.lift(&moves, &diagonal);
                if lift.is_finite() {
                    join.shift(&mut moves, &diagonal, -lift);
                }
            }
            moves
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
            let ap = Sums::new(p.iter().map(|x| [prior * x[0], prior * x[1]]), &fixed);
            let (ap, observed_variance) = model.spread(ap, |band, px, give| {
                let edges = band.edges(px);
                let amount = |term: &CoordinateTerm| {
                    let p = p[term.site as usize];
                    f64::from(term.direction[0]) * p[0] + f64::from(term.direction[1]) * p[1]
                };
                if let [edge] = edges {
                    let amount: f64 = band.terms(edge).iter().map(amount).sum();
                    let force = amount * edge.norm;
                    for term in band.terms(edge) {
                        give.add(term, |d| d * force);
                    }
                    return amount * amount * edge.variance;
                }
                let mut shift = [0.; 6];
                for edge in edges {
                    for term in band.terms(edge) {
                        let amount = amount(term);
                        for (v, c) in shift.iter_mut().zip(&edge.contrast) {
                            *v += amount * f64::from(*c);
                        }
                    }
                }
                for edge in edges {
                    let force: f64 = shift.iter().zip(&edge.contrast).map(|(v, &c)| v * f64::from(c)).sum();
                    for term in band.terms(edge) {
                        give.add(term, |d| d * force);
                    }
                }
                let white_alpha = shift[3] + shift[4] + shift[5];
                (white_alpha * white_alpha + (0..3).map(|c| (shift[c] + shift[c + 3]).powi(2)).sum::<f64>()) / 3.
            });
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
            let mut proposed: Vec<_> = old
                .iter()
                .zip(&delta)
                .map(|(v, d)| [v[0] + reach(d[0]), v[1] + reach(d[1])])
                .collect();
            straighten(g, &mut joins, &mut proposed, &diagonal);
            let new_model = linearize(g, src, field, &places, cancel)?;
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
    opening
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contour_fitting::{Cubic, FitRegion};
    use crate::fitting::FitNode;

    /// Two curves that leave one point, turned by half of `corner` to either side of a
    /// straight run and bent by `bend` over eight pixels.
    fn meeting(corner: f64, bend: f64, handle: f64) -> [[f64; 8]; 2] {
        [-1., 1.].map(|side| {
            let (sin, cos) = libm::sincos(corner / 2.);
            let at = |x: f64, y: f64| [side * (x * cos + y * sin), x * sin - y * cos];
            let points = [at(0., 0.), at(handle, 0.), at(5., bend / 3.), at(8., bend)];
            std::array::from_fn(|k| points[k / 2][k % 2])
        })
    }

    #[test]
    fn a_corner_is_told_from_a_bend() {
        for bend in [-3., 0., 3.] {
            assert!(corner_angle(&meeting(0., bend, 2.7).map(|p| walk(&p, CORNER_REACH))) < SHALLOW_CORNER, "{bend}");
            assert!(corner_angle(&meeting(1., bend, 2.7).map(|p| walk(&p, CORNER_REACH))) > SHALLOW_CORNER, "{bend}");
        }
        // A short handle that points aside makes no corner.
        let mut curves = meeting(0., 1., 0.1);
        curves[0][3] = 0.2;
        assert!(corner_angle(&curves.map(|p| walk(&p, CORNER_REACH))) < SHALLOW_CORNER);
    }

    #[test]
    fn a_straight_side_must_continue_beyond_the_local_kink() {
        for (height, straight) in [(0., true), (2., false)] {
            let curves = [-1., 1.].map(|s| [0., 0., 4. * s, 1., 12. * s, 0., 18. * s, height]);
            let near = curves.each_ref().map(|p| walk(p, CORNER_REACH));
            assert!(corner_angle(&near) > SHALLOW_CORNER);
            assert_eq!(flat_ink_continues([0.; 2], &curves, &near), straight);
        }
    }

    #[test]
    fn a_marked_corner_stays_only_if_the_curves_turn_there() {
        // At 0.35 radians the midpoint stays within half a pixel but still moves away.
        for (corner, joined) in [(0.15, 1), (0.35, 0), (0.4, 0), (0.5, 0), (1., 0)] {
            let [before, after] = meeting(corner, 1., 2.7).map(|p| p.map(|v| v + 16.));
            let backwards = [6, 7, 4, 5, 2, 3, 0, 1].map(|k| before[k]);
            let g = FittedGeometry {
                layers: None,
                cubic_storage_slots: 2,
                cubics: [backwards, after].into_iter().enumerate().map(|(index, points)| Cubic { index, points }).collect(),
                nodes: [[before[6], before[7]], [16.; 2], [after[6], after[7]]]
                    .map(|[x, y]| FitNode { x, y, kind: 4, cubic: -1 })
                    .into(),
                regions: vec![FitRegion {
                    bgra: [0; 4],
                    pixel_count: 1,
                    color_index: 0,
                    parent: -1,
                    contour: vec![0, 1, 2],
                    boundary: vec![],
                    edges: vec![[0, 1, -1, 0, 1, 0, 1], [1, 1, -1, 1, 2, 1, 2]],
                }],
            };
            let image = OwnedImage { bgra: vec![0; 4 * 32 * 32], width: 32, height: 32 };
            for flat_jpeg in [false, true] {
                assert_eq!(smooth_joins(&g, &image, flat_jpeg).unwrap().len(), joined, "{corner}, flat JPEG {flat_jpeg}");
            }
        }
    }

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
    for y in 0..h {
        for p in rows.row(y) {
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
            colors: [[20,40,60],[100,120,140]], middle: vec![],
        })]);
        let field = PaintField { colors: &colors, paints: &paints };
        let row: [u8; 12] = [60,40,20,255,130,110,90,255,140,120,100,255];
        let source = OwnedImage { width: 3, height: 2, bgra: row.repeat(2) };
        let sites = (0..6).collect::<Vec<_>>();
        let sites = Sites { nodes: &sites, handles: 6, fixed: &[[false; 2]; 6] };
        let model = linearize(&geometry, &source, &field, &sites, &AtomicBool::new(false)).unwrap();
        assert_eq!(model.loss, 0.);
        assert!(model.bands.iter().flat_map(|band| &band.edges).any(|edge| edge.contrast[0].abs() == 40.));
    }

}
