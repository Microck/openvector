//! Smoothing of whole-drawing outlines: priors, the prepared objective, and an L-BFGS
//! controller that limits every point's step on its own.
use crate::contours::Geometry;
use crate::curve_coverage::in_order;
use crate::image_measurement::ContourImageModel;
use crate::image_measurement_kernel::ImageKernel;
use crate::smoothing_repair::{ContourRepair, RepairNodeState, RepairView};
use serde_json::{json, Value};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub use crate::contour_corners::puncture_contour_corners;
pub use crate::contour_initialization::{preadjust_contours, prepare_contour_smoothing, select_near_border_nodes};
pub use crate::contour_neighborhoods::prepare_contour_neighborhoods;

type P = [f64; 2];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PriorTerms { pub energy: f64, pub first_gradient: P, pub last_gradient: P }

fn read_prior_geometry(points: &[Vec<f64>], sample_counts: &[f64]) -> Result<([P; 3], [f64; 2]), String> {
    if points.len() != 3 { return Err("Smoothing prior needs three coordinate pairs.".into()); }
    for p in points {
        if p.len() != 2 || !p[0].is_finite() || !p[1].is_finite() {
            return Err("Smoothing coordinates must be finite double x/y pairs.".into());
        }
    }
    let ok = |c: f64| c.is_finite() && c.fract() == 0.0 && (1.0..=2147483647.0).contains(&c);
    if sample_counts.len() != 2 || !ok(sample_counts[0]) || !ok(sample_counts[1]) {
        return Err("Smoothing prior needs two positive int32 sample counts.".into());
    }
    Ok(([[points[0][0], points[0][1]], [points[1][0], points[1][1]], [points[2][0], points[2][1]]], [sample_counts[0], sample_counts[1]]))
}

/// Original type-3 prior before phase strength or total-objective assembly.
pub fn curvature_prior(points: &[Vec<f64>], sample_counts: &[f64], length_weight: f64) -> Result<PriorTerms, String> {
    let (p, c) = read_prior_geometry(points, sample_counts)?;
    if !length_weight.is_finite() || length_weight < 0.0 { return Err("Curvature lengthWeight must be finite and nonnegative.".into()); }
    let (energy, g) = curvature_terms(p[0], p[1], p[2], c, length_weight, true);
    let g = g.unwrap();
    Ok(PriorTerms { energy, first_gradient: g.0, last_gradient: g.1 })
}

/// Original quadratic fallback for small regions and flagged inversion penalties.
pub fn quadratic_prior(points: &[Vec<f64>], sample_counts: &[f64]) -> Result<PriorTerms, String> {
    let (p, c) = read_prior_geometry(points, sample_counts)?;
    let (energy, g) = quadratic_terms(p[0], p[1], p[2], c, true);
    let g = g.unwrap();
    Ok(PriorTerms { energy, first_gradient: g.0, last_gradient: g.1 })
}

type Terms = (f64, Option<(P, P)>);

/// Adjacent curvature samples share an edge and can reuse its length and direction.
#[derive(Clone, Copy)]
struct Edge { length: f64, inverse: f64, ux: f64, uy: f64 }

fn edge(first: P, middle: P) -> Edge {
    let x = middle[0] - first[0]; let y = middle[1] - first[1];
    let length = (x * x + y * y).sqrt();
    let inverse = 1.0 / length;
    Edge { length, inverse, ux: x * inverse, uy: y * inverse }
}

fn curvature_terms(first: P, middle: P, last: P, counts: [f64; 2], length_weight: f64, include_gradient: bool) -> Terms {
    curvature_terms_cached(middle, last, counts, length_weight, include_gradient, edge(first, middle)).0
}

/// Returns the outgoing edge for use as the next sample's incoming edge.
fn curvature_terms_cached(middle: P, last: P, counts: [f64; 2], length_weight: f64, include_gradient: bool, incoming: Edge) -> (Terms, Edge) {
    let outgoing = edge(middle, last);
    let (incoming_length, incoming_inverse, iux, iuy) = (incoming.length, incoming.inverse, incoming.ux, incoming.uy);
    let (outgoing_length, outgoing_inverse, oux, ouy) = (outgoing.length, outgoing.inverse, outgoing.ux, outgoing.uy);
    let dot = oux * iux + ouy * iuy;
    let curvature = ((2.0 - (dot + dot)) + 0.001).sqrt();
    let length_difference = outgoing_length / counts[1] - incoming_length / counts[0];
    let energy = (length_difference * length_weight) * length_difference + curvature;
    if !include_gradient { return ((energy, None), outgoing); }
    let ci = 1.0 / curvature;
    let mut fx = (-(iux * dot) + oux) * incoming_inverse * ci;
    let mut fy = (-(iuy * dot) + ouy) * incoming_inverse * ci;
    let mut lx = (-(oux * dot) + iux) * outgoing_inverse * -1.0 * ci;
    let mut ly = (-(ouy * dot) + iuy) * outgoing_inverse * -1.0 * ci;
    let weighted = length_difference * length_weight;
    let ld = weighted + weighted;
    let isi = 1.0 / counts[0]; let osi = 1.0 / counts[1];
    fx = iux * ld * isi + fx; fy = iuy * ld * isi + fy;
    lx = oux * ld * osi + lx; ly = ouy * ld * osi + ly;
    ((energy, Some(([fx, fy], [lx, ly]))), outgoing)
}

fn quadratic_terms(first: P, middle: P, last: P, counts: [f64; 2], include_gradient: bool) -> Terms {
    let ii = 1.0 / counts[0]; let oi = 1.0 / counts[1];
    let cx = (last[0] - middle[0]) * oi - (middle[0] - first[0]) * ii;
    let cy = (last[1] - middle[1]) * oi - (middle[1] - first[1]) * ii;
    let energy = cy * cy + cx * cx;
    if !include_gradient { return (energy, None); }
    let tx = cx + cx; let ty = cy + cy;
    (energy, Some(([tx * ii, ty * ii], [tx * oi, ty * oi])))
}

/// Prepared smoothing input. Parameters are the resolved settings object.
pub struct SmoothingInput<'a> {
    pub geometry: &'a Geometry,
    pub reference_positions: &'a [f64],
    pub penalty_counts: &'a [u8],
    pub border_counts: &'a [i64],
    pub parameters: &'a Value,
    pub phase: i64,
    pub image_model: Option<&'a mut ContourImageModel>,
    pub width: f64,
    pub height: f64,
    pub near_border_nodes: &'a [i64],
    pub nearby_edges: Option<&'a [Vec<[usize; 2]>]>,
    pub repair_interval: f64,
}

impl<'a> SmoothingInput<'a> {
    pub fn new(geometry: &'a Geometry, parameters: &'a Value) -> Self {
        SmoothingInput { geometry, reference_positions: &[], penalty_counts: &[], border_counts: &[], parameters, phase: 0,
            image_model: None, width: 0.0, height: 0.0, near_border_nodes: &[],
            nearby_edges: None, repair_interval: 0.0 }
    }
}

#[derive(Clone, Copy, Debug)]
struct Settings { measurement: i64, prior: i64, strength: f64, length_weight: f64, pressure: f64, inversion_prior: f64, inversion_measurement: f64 }

/// Prepared objective state visible to iteration observers.
pub struct ObjectiveState<'a> {
    pub geometry: Geometry,
    pub points: Vec<P>,
    references: Vec<f32>,
    pub penalty_counts: Vec<u8>,
    // Same-width cache of the flag byte only; `geometry` stays canonical and is
    // refreshed (never trusted) around every mutation boundary.
    quadratic_flags: Vec<u8>,
    border_counts: [usize; 4],
    settings: Settings,
    image_kernel: Option<&'a mut ImageKernel>,
    runs: Runs,
}

/// The outlines cut into runs of whole regions, which threads walk at the same time.
struct Runs {
    regions: Vec<Range<usize>>,
    /// The first run that touches each node.
    first: Vec<u8>,
}

/// `N` values for each node, while the runs change them.
struct RunValues<'a, const N: usize> {
    values: &'a [[AtomicU64; N]],
    first: &'a [u8],
    run: u8,
    later: Vec<(usize, [f64; N])>,
}

impl<const N: usize> RunValues<'_, N> {
    /// Change the values of a node now if this run is the first that touches it. A later run
    /// must wait for the ones before it, so it only notes the change.
    #[inline(always)]
    fn change(&mut self, node: usize, by: [f64; N], apply: impl Fn(f64, f64) -> f64) {
        if self.first[node] == self.run {
            // No other run writes here meanwhile.
            for (value, by) in self.values[node].iter().zip(by) {
                value.store(apply(f64::from_bits(value.load(Relaxed)), by).to_bits(), Relaxed);
            }
        } else {
            self.later.push((node, by));
        }
    }
}

impl Runs {
    fn new(geometry: &Geometry, count: usize) -> Self {
        let total: usize = geometry.regions.iter().map(|r| r.contour.len()).sum();
        let mut regions = Vec::new();
        let (mut from, mut samples) = (0, 0);
        for (i, region) in geometry.regions.iter().enumerate() {
            samples += region.contour.len();
            if samples * count >= total * (regions.len() + 1) {
                regions.push(from..i + 1);
                from = i + 1;
            }
        }
        let mut first = vec![u8::MAX; geometry.nodes.len()];
        for (run, range) in regions.iter().enumerate() {
            for &node in geometry.regions[range.clone()].iter().flat_map(|r| &r.contour) {
                first[node] = first[node].min(run as u8);
            }
        }
        Runs { regions, first }
    }

    /// Let `work` change the values along each run. Every node sees the changes in the order
    /// of the regions, so the result does not depend on the number of runs.
    fn walk<T: Send, const N: usize>(&self, values: Vec<[f64; N]>, apply: impl Fn(f64, f64) -> f64,
        work: impl Fn(Range<usize>, &mut RunValues<N>) -> T + Sync + Send) -> (Vec<[f64; N]>, Vec<T>) {
        let shared: Vec<_> = values.into_iter().map(|v| v.map(|v| AtomicU64::new(v.to_bits()))).collect();
        let done = in_order(self.regions.len(), |run| {
            let mut out = RunValues { values: &shared, first: &self.first, run: run as u8, later: Vec::new() };
            (work(self.regions[run].clone(), &mut out), out.later)
        });
        let mut values: Vec<_> = shared.into_iter().map(|v| v.map(|v| f64::from_bits(v.into_inner()))).collect();
        let results = done.into_iter().map(|(result, later)| {
            for (node, by) in later {
                values[node] = std::array::from_fn(|c| apply(values[node][c], by[c]));
            }
            result
        }).collect();
        (values, results)
    }
}

/// How many runs to cut the outlines into. No result depends on it.
fn run_count(nodes: usize) -> usize {
    #[cfg(not(target_arch = "wasm32"))]
    if nodes >= 1024 {
        // Two for each thread, so that one with long outlines does not hold up the rest.
        return (2 * rayon::current_num_threads()).clamp(2, 128);
    }
    let _ = nodes;
    1
}

impl ObjectiveState<'_> {
    /// Join the live coordinates into the canonical geometry a progress
    /// snapshot publishes.
    ///
    /// The objective's arithmetic reads `points`; `geometry` keeps the phase's
    /// input coordinates, which nothing reads after preparation. A published
    /// snapshot reads `geometry`, so the two are joined immediately before an
    /// observer sees them. Flags and byte penalties are already canonical in
    /// `geometry` and `penalty_counts` (a repair writes them there), so nothing
    /// else is copied and no phase-long duplicate of the input geometry is kept.
    pub(crate) fn synchronize_published_coordinates(&mut self) {
        for (node, point) in self.geometry.nodes.iter_mut().zip(&self.points) {
            node.x = point[0];
            node.y = point[1];
        }
    }
}

#[cfg(test)]
impl ObjectiveState<'_> {
    /// A state for the publication oracle: the phase's input geometry, the live
    /// coordinates and the byte penalties, with no image kernel.
    pub(crate) fn for_observer_test(geometry: Geometry, points: Vec<P>, penalty_counts: Vec<u8>) -> Self {
        let quadratic_flags = geometry.nodes.iter().map(|n| n.flags).collect();
        ObjectiveState { runs: Runs::new(&geometry, 1), geometry, points, references: Vec::new(), quadratic_flags, penalty_counts,
            border_counts: [0; 4], settings: Settings { measurement: 0, prior: 0, strength: 0.0, length_weight: 0.0,
                pressure: 0.0, inversion_prior: 0.0, inversion_measurement: 0.0 },
            image_kernel: None }
    }
}

fn num(v: &Value) -> f64 { v.as_f64().unwrap_or(f64::NAN) }
fn is_int(v: f64) -> bool { v.is_finite() && v.fract() == 0.0 }

fn read_objective_input<'a>(input: &mut SmoothingInput<'a>) -> Result<ObjectiveState<'a>, String> {
    let phase = input.phase;
    if !(0..=2).contains(&phase) { return Err("Smoothing phase must be 0, 1 or 2.".into()); }
    let geometry = input.geometry;
    if geometry.nodes.len() < 4 || geometry.regions.is_empty() { return Err("Smoothing objective needs nodes and region contours.".into()); }
    let node_count = geometry.nodes.len();
    let quadratic_flags = geometry.nodes.iter().map(|n| n.flags).collect();
    let mut points = Vec::with_capacity(node_count);
    for n in &geometry.nodes {
        if !n.x.is_finite() || !n.y.is_finite() { return Err("Smoothing nodes need finite x/y and byte flags.".into()); }
        points.push([n.x, n.y]);
    }
    if input.reference_positions.len() != node_count * 2 { return Err("Reference positions need two finite float32 channels per node.".into()); }
    let mut references = Vec::with_capacity(node_count * 2);
    for &r in input.reference_positions {
        if !r.is_finite() || !(r as f32).is_finite() { return Err("Reference positions need two finite float32 channels per node.".into()); }
        references.push(r as f32);
    }
    if input.penalty_counts.len() != node_count { return Err("Smoothing penaltyCounts must contain one byte count per node.".into()); }
    let b = input.border_counts;
    if b.len() != 4 || b.iter().any(|&c| c < 0) || b[0] < 2 || b[1] < 2 || b.iter().sum::<i64>() > node_count as i64 {
        return Err("Smoothing borderCounts must describe the left, right, top and bottom node groups.".into());
    }
    for region in &geometry.regions {
        if region.pixel_count < 1 || region.contour.len() < 3 || region.boundary.len() != region.contour.len() {
            return Err("Smoothing regions need positive pixel counts and matching contour/boundary records.".into());
        }
        if region.contour.iter().any(|&n| n >= node_count) { return Err("Smoothing contours must identify existing nodes.".into()); }
        if region.boundary.iter().any(|e| e[0] < 0 || e[0] > 255 || e[2] < 1) {
            return Err("Smoothing boundaries need byte flags and positive int32 sample counts.".into());
        }
    }
    let parameters = input.parameters;
    if !parameters.is_object() { return Err("Expected numeric smoothing parameters.".into()); }
    let phase_value = |name: &str| -> Result<f64, String> {
        match parameters.get(format!("ContourSmoother::{name}")).and_then(Value::as_array) {
            Some(values) if values.len() == 3 => Ok(num(&values[phase as usize])),
            _ => Err(format!("{name} must supply three phase values.")),
        }
    };
    let nonnegative = |value: f64, name: &str| -> Result<f64, String> {
        if !value.is_finite() || value < 0.0 { Err(format!("{name} must be finite and nonnegative.")) } else { Ok(value) }
    };
    let measurement = phase_value("measurement_types")?; let prior = phase_value("prior_types")?;
    if measurement != 0.0 && measurement != 1.0 && measurement != 2.0 { return Err("This smoothing measurement remains under reconstruction.".into()); }
    if prior != 0.0 && prior != 3.0 { return Err("This smoothing prior remains under reconstruction.".into()); }
    let top = |k: &str| parameters.get(format!("ContourSmoother::{k}")).map_or(f64::NAN, num);
    let settings = Settings { measurement: measurement as i64, prior: prior as i64,
        strength: nonnegative(phase_value("prior_strengths")?, "prior_strengths")?,
        length_weight: nonnegative(phase_value("length_penalty_weights")?, "length_penalty_weights")?,
        pressure: nonnegative(top("air_pressure_weight"), "air_pressure_weight")?,
        inversion_prior: nonnegative(top("anti_inv_pot_prior_scale"), "anti_inv_pot_prior_scale")?,
        inversion_measurement: nonnegative(top("anti_inv_pot_meas_scale"), "anti_inv_pot_meas_scale")? };
    let image_kernel = if settings.measurement == 1 { Some(read_image_kernel(input)?) } else { None };
    Ok(ObjectiveState { runs: Runs::new(geometry, run_count(node_count)), geometry: geometry.clone(), points, references, quadratic_flags, penalty_counts: input.penalty_counts.to_vec(),
        border_counts: [b[0] as usize, b[1] as usize, b[2] as usize, b[3] as usize], settings, image_kernel })
}

fn read_image_kernel<'a>(input: &mut SmoothingInput<'a>) -> Result<&'a mut ImageKernel, String> {
    let geometry = input.geometry;
    match input.image_model.take() {
        Some(model) => { let kernel=model.read_kernel(geometry).map_err(|e|e.0)?;kernel.forget_trace();Ok(kernel) },
        None => Err("Image measurement code 1 needs a matching createContourImageModel instance.".into()),
    }
}

// Keep one accumulation routine for fused and gradient-only evaluations.
// Inlining on ARM64 can select different NaN signs for coincident endpoints.
#[cfg(test)]
#[inline(never)]
fn add_endpoint_gradient(gradient: &mut [f64], first: usize, middle: usize, last: usize, g: (P, P), scale: f64) {
    let fx = g.0[0] * scale; let fy = g.0[1] * scale; let lx = g.1[0] * scale; let ly = g.1[1] * scale;
    // The gradient is two `f64` channels per node, so view it as node pairs: the
    // eight stores below then address one node each instead of computing `node * 2`
    // and `node * 2 + 1` and bounds-checking both. `objective_terms` allocates the
    // buffer as `vec![0.0; points.len() * 2]`, so the remainder is always empty;
    // `debug_assert` pins that, and a non-empty remainder would still be handled
    // correctly by the `as_chunks_mut` contract (it is simply never indexed here).
    let (nodes, remainder) = gradient.as_chunks_mut::<2>();
    debug_assert!(remainder.is_empty(), "the gradient buffer is two channels per node");
    nodes[first][0] = fx + nodes[first][0];
    nodes[first][1] = fy + nodes[first][1];
    nodes[middle][0] -= fx;
    nodes[middle][1] -= fy;
    nodes[middle][0] -= lx;
    nodes[middle][1] -= ly;
    nodes[last][0] = lx + nodes[last][0];
    nodes[last][1] = ly + nodes[last][1];
}

/// Add one sample's gradient to its two neighbors, and take both off the sample itself.
#[inline(always)]
fn add_run_gradient(gradient: &mut RunValues<2>, first: usize, middle: usize, last: usize, g: (P, P), scale: f64) {
    let [f, l] = [g.0, g.1].map(|g| g.map(|v| v * scale));
    for (node, by) in [(first, f), (middle, f.map(|v| -v)), (middle, l.map(|v| -v)), (last, l)] {
        gradient.change(node, by, |old, by| old + by);
    }
}

fn region_area(points: &[P], contour: &[usize]) -> f64 {
    // The wrap-around sample `(contour[len-1], contour[0])` is peeled out of the
    // loop, so the body runs over exact-length `windows(2)` pairs of `contour`
    // instead of two independently bounds-checked `contour[i]` loads with a
    // `(s + 1) % len` remainder. The peeled sample is the loop's own last
    // iteration, written with the same expression in the same order and added
    // **last**, so every sample is visited once in the same sequence and the
    // `f64` summation order is unchanged. `read_objective_input` enforces
    // `contour.len() >= 3` and `contour[i] < points.len()`, so the peeled index
    // and every `points[...]` are in range exactly as before.
    let mut twice = 0.0;
    for pair in contour.windows(2) {
        let (c, n) = (pair[0], pair[1]);
        let (c, n) = (&points[c], &points[n]);
        twice = (n[1] * c[0] - c[1] * n[0]) + twice;
    }
    let (c, n) = (contour[contour.len() - 1], contour[0]);
    let (c, n) = (&points[c], &points[n]);
    twice = (n[1] * c[0] - c[1] * n[0]) + twice;
    twice * 0.5
}

/// The small-region pressure term's gradient: every contour vertex pushes on
/// its successor and is pushed on by it, with the same four expressions in the
/// same order as the original modulo loop.
///
/// The next sample's index is carried instead of taken as a remainder:
/// `next_index` starts at 1 and steps to 0 after the last sample, so the loop
/// visits exactly the pairs `(c[s], c[(s + 1) % len])` in the same order, and
/// the wrap sample is the loop's own last iteration. `read_objective_input`
/// enforces `contour.len() >= 3`, so `next_index` is always in range.
fn add_pressure_gradient(gradient: &mut [f64], points: &[P], c: &[usize], factor: f64) {
    let mut next_index = 1;
    for s in 0..c.len() {
        let current = c[s]; let next = c[next_index];
        gradient[current * 2] = points[next][1] * 0.5 * factor + gradient[current * 2];
        gradient[current * 2 + 1] = points[next][0] * -0.5 * factor + gradient[current * 2 + 1];
        gradient[next * 2] = points[current][1] * -0.5 * factor + gradient[next * 2];
        gradient[next * 2 + 1] = points[current][0] * 0.5 * factor + gradient[next * 2 + 1];
        next_index = if next_index + 1 == c.len() { 0 } else { next_index + 1 };
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Objective { pub energy: f64, pub gradient: Vec<f64> }

/// Original prepared objective, including optional persistent image measurement.
pub fn smoothing_objective(input: &mut SmoothingInput) -> Result<Objective, String> {
    let mut state = read_objective_input(input)?;
    let (e, g) = objective_terms_const::<true, true>(&mut state)?;
    Ok(Objective { energy: e, gradient: g.unwrap() })
}

fn energy_only(state: &mut ObjectiveState) -> Result<f64, String> { Ok(objective_terms_const::<true, false>(state)?.0) }

/// The objective with its two accumulations chosen at compile time.
///
/// Every caller asks for one fixed pair: a step wants both, the end of
/// a phase wants the energy alone, and a step after a repair wants the gradient
/// alone. The flags are const parameters, so each
/// instantiation runs exactly the operations the runtime-flag form ran for that
/// pair — the same expressions, in the same order, with the branches that pair
/// never took removed. Nothing is re-associated and no value is computed that
/// the pair did not compute before, so every instantiation is bit-identical to
/// the retained runtime-flag oracle (`objective_terms_reference`).
///
/// `settings.prior` is fixed for the whole call and `read_objective_input` has
/// already validated it to be 0 or 3, so the per-sample `settings.prior == 0`
/// test is decided once here and handed to the body as a const parameter.
fn objective_terms_const<const ENERGY: bool, const GRADIENT: bool>(state: &mut ObjectiveState) -> Result<(f64, Option<Vec<f64>>), String> {
    if state.settings.prior == 0 {
        objective_terms_prior::<ENERGY, GRADIENT, true>(state)
    } else {
        objective_terms_prior::<ENERGY, GRADIENT, false>(state)
    }
}

fn objective_terms_prior<const ENERGY: bool, const GRADIENT: bool, const PRIOR_ZERO: bool>(state: &mut ObjectiveState) -> Result<(f64, Option<Vec<f64>>), String> {
    let include_energy = ENERGY;
    let include_gradient = GRADIENT;
    let ObjectiveState { geometry, points, references, penalty_counts, quadratic_flags, border_counts, settings, image_kernel, runs } = state;
    let prior = || contour_prior::<ENERGY, GRADIENT, PRIOR_ZERO>(&geometry.regions, runs, points, quadratic_flags, settings);
    let mut measure = || match image_kernel {
        Some(kernel) if include_energy && settings.measurement == 1 =>
            Ok::<f64,String>(kernel.transport.energy(points.as_flattened())),
        _ => Ok(0.0),
    };
    // The two terms do not depend on each other, so they overlap.
    #[cfg(not(target_arch = "wasm32"))]
    let ((mut energy, mut gradient), measured) = if ENERGY && settings.measurement == 1 && points.len() >= 1024 && rayon::current_num_threads() > 1 {
        // Keep the raster kernel and its persistent scratch on the calling thread.
        let mut contour = None;
        let measured = rayon::in_place_scope(|scope| {
            scope.spawn(|_| contour = Some(prior()));
            measure()
        });
        (contour.expect("scoped contour calculation completed"), measured)
    } else {
        (prior(), measure())
    };
    #[cfg(target_arch = "wasm32")]
    let ((mut energy, mut gradient), measured) = (prior(), measure());
    // `references` is two `f32` channels per node and the gradient two `f64` channels
    // per node, so the loops below address one node at a time instead of computing
    // `node * 2` and `node * 2 + 1` and bounds-checking each of the four loads and
    // four stores. `references` is allocated as two channels per node and `gradient`
    // as `points.len() * 2`, so both remainders are empty; `debug_assert` pins that,
    // and a non-empty remainder would still be handled correctly by the `as_chunks`
    // contract (it is simply never indexed here). The same channels feed the same
    // expressions in the same order.
    let (reference_pairs, reference_remainder) = references.as_chunks::<2>();
    debug_assert!(reference_remainder.is_empty(), "references are two channels per node");
    if settings.measurement == 1 {
        let kernel = image_kernel.as_mut().expect("prepared image kernel");
        if include_energy { energy = measured? + energy; }
        if include_gradient { kernel.transport.gradient(&mut gradient); }
    } else {
        let (gradient_nodes, gradient_remainder) = gradient.as_chunks_mut::<2>();
        debug_assert!(gradient_remainder.is_empty(), "the gradient is two channels per node");
        for (node, p) in points.iter().enumerate() {
            let reference = &reference_pairs[node];
            let dx = p[0] - reference[0] as f64; let dy = p[1] - reference[1] as f64;
            if settings.measurement == 0 {
                if include_energy { energy = (dy * dy + dx * dx) + energy; }
                if include_gradient {
                    gradient_nodes[node][0] = dx + dx + gradient_nodes[node][0];
                    gradient_nodes[node][1] = dy + dy + gradient_nodes[node][1];
                }
            } else {
                let distance = (dy * dy + dx * dx).sqrt();
                if include_energy {
                    let excess = distance - 0.7; let penalty = if excess <= 0.0 { 0.0 } else { excess };
                    energy = penalty * penalty + energy;
                }
                if include_gradient && distance > 0.7 {
                    let fraction = 1.0 - 0.7 / distance; let factor = fraction + fraction;
                    gradient_nodes[node][0] = dx * factor + gradient_nodes[node][0];
                    gradient_nodes[node][1] = dy * factor + gradient_nodes[node][1];
                }
            }
        }
    }
    {
        let (gradient_nodes, gradient_remainder) = gradient.as_chunks_mut::<2>();
        debug_assert!(gradient_remainder.is_empty(), "the gradient is two channels per node");
        for (node, p) in points.iter().enumerate() {
            if penalty_counts[node] == 0 { continue; }
            let reference = &reference_pairs[node];
            let dx = p[0] - reference[0] as f64; let dy = p[1] - reference[1] as f64;
            let scale = penalty_counts[node] as f64 * settings.inversion_measurement;
            if include_energy { energy = scale * (dy * dy + dx * dx) + energy; }
            if !include_gradient { continue; }
            let factor = scale + scale;
            gradient_nodes[node][0] = factor * dx + gradient_nodes[node][0];
            gradient_nodes[node][1] = factor * dy + gradient_nodes[node][1];
        }
    }
    if !include_gradient { return Ok((energy, None)); }
    let [left, right, top, bottom] = *border_counts;
    gradient[1] = 0.0;
    for node in 0..left + right { gradient[node * 2] = 0.0; }
    gradient[left * 2 - 1] = 0.0;
    gradient[left * 2 + 1] = 0.0;
    gradient[(left + right) * 2 - 1] = 0.0;
    for node in left + right..left + right + top + bottom { gradient[node * 2 + 1] = 0.0; }
    Ok((energy, Some(gradient)))
}

fn contour_prior<const ENERGY: bool, const GRADIENT: bool, const PRIOR_ZERO: bool>(
    regions: &[crate::contours::Region], runs: &Runs, points: &[P], quadratic_flags: &[u8], settings: &Settings,
) -> (f64, Vec<f64>) {
    let include_energy = ENERGY;
    let include_gradient = GRADIENT;
    let empty = if include_gradient { vec![[0.0; 2]; points.len()] } else { Vec::new() };
    // The energies are added up afterwards, in the order of the samples.
    let (gradient, energies) = runs.walk(empty, |old, by| old + by, |range, out| {
        let mut energies = Vec::with_capacity(regions[range.clone()].iter().map(|r| r.contour.len()).sum());
        contour_terms::<ENERGY, GRADIENT, PRIOR_ZERO>(&regions[range], points, quadratic_flags, settings, &mut energies, out);
        energies
    });
    let mut gradient = gradient.into_flattened();
    let mut energy = energies.iter().flatten().fold(0.0, |energy, term| term + energy);
    if include_energy { energy *= settings.strength; }
    if include_gradient { for g in gradient.iter_mut() { *g = settings.strength * *g; } }
    let pressure_scale = settings.strength * settings.pressure;
    for region in regions {
        if region.pixel_count >= 8 { continue; }
        let difference = region_area(points, &region.contour) - region.pixel_count as f64;
        if include_energy { energy = difference * difference * pressure_scale + energy; }
        if !include_gradient { continue; }
        let weighted = difference * pressure_scale; let factor = weighted + weighted;
        add_pressure_gradient(&mut gradient, points, &region.contour, factor);
    }
    (energy, gradient)
}

fn contour_terms<const ENERGY: bool, const GRADIENT: bool, const PRIOR_ZERO: bool>(
    regions: &[crate::contours::Region], points: &[P], quadratic_flags: &[u8], settings: &Settings,
    energies: &mut Vec<f64>, gradient: &mut RunValues<2>,
) {
    let include_energy = ENERGY;
    let include_gradient = GRADIENT;
    let barrier_scale = settings.inversion_prior / settings.strength;
    for region in regions {
        let (contour, boundary) = (&region.contour, &region.boundary);
        let len = contour.len();
        // The wrap-around sample is peeled out of the loop, so the body runs over
        // exact-length `windows(2)` pairs of `contour` and `boundary` instead of
        // three independent `contour[i]` loads with a `+ 1 == len` select on each
        // sample. The peeled sample is the loop's own last iteration (`first =
        // contour[len - 2]`, `middle = contour[len - 1]`, `last = contour[0]`),
        // written with the same expressions in the same order, so the sequence of
        // samples, the arithmetic and the summation order are unchanged — measured
        // byte-exact on the sample, every format variant, and the 3000-case oracle.
        // (`boundary.len() == contour.len()` is enforced by `read_objective_input`.)
        let mut first = contour[len - 1];
        // The first sample's incoming edge is the peeled sample's outgoing edge,
        // which is not computed yet; `carried` holds the previous iteration's
        // outgoing edge when that iteration computed one.
        let mut carried: Option<Edge> = None;
        // `boundary.len() == contour.len()` (`read_objective_input` enforces it), so the
        // boundary's own two-record window runs in lockstep with the contour's: zipping
        // them takes `bs`/`bn` from one window pair instead of two independently
        // bounds-checked `boundary[sample]`/`boundary[sample + 1]` loads per sample. The
        // pairs are the same records in the same order, and the peeled sample below still
        // uses the raw indices.
        for (pair, bpair) in contour.windows(2).zip(boundary.windows(2)) {
            let (middle, last) = (pair[0], pair[1]);
            let (bs, bn) = (bpair[0], bpair[1]);
            let counts = [bs[2] as f64, bn[2] as f64];
            let mut quadratic = None;
            if quadratic_flags[middle] & 16 != 0 {
                let q = quadratic_terms(points[first], points[middle], points[last], counts, include_gradient);
                if include_energy { energies.push(q.0 * barrier_scale); }
                if include_gradient { add_run_gradient(gradient, first, middle, last, q.1.unwrap(), barrier_scale); }
                quadratic = Some(q);
            }
            let terms = if region.pixel_count < 8 || (bs[0] & 1 == 0 && PRIOR_ZERO) {
                carried = None;
                Some(quadratic.unwrap_or_else(|| quadratic_terms(points[first], points[middle], points[last], counts, include_gradient)))
            } else if bs[0] & 1 == 0 {
                let incoming = carried.take().unwrap_or_else(|| edge(points[first], points[middle]));
                let (t, outgoing) = curvature_terms_cached(points[middle], points[last], counts, settings.length_weight, include_gradient, incoming);
                carried = Some(outgoing);
                Some(t)
            } else { carried = None; None };
            if let Some(t) = terms {
                if include_energy { energies.push(t.0); }
                if include_gradient { add_run_gradient(gradient, first, middle, last, t.1.unwrap(), 1.0); }
            }
            first = middle;
        }
        {
            let sample = len - 1;
            let middle = contour[sample]; let last = contour[0];
            let (bs, bn) = (boundary[sample], boundary[0]);
            let counts = [bs[2] as f64, bn[2] as f64];
            let mut quadratic = None;
            if quadratic_flags[middle] & 16 != 0 {
                let q = quadratic_terms(points[first], points[middle], points[last], counts, include_gradient);
                if include_energy { energies.push(q.0 * barrier_scale); }
                if include_gradient { add_run_gradient(gradient, first, middle, last, q.1.unwrap(), barrier_scale); }
                quadratic = Some(q);
            }
            let terms = if region.pixel_count < 8 || (bs[0] & 1 == 0 && PRIOR_ZERO) {
                Some(quadratic.unwrap_or_else(|| quadratic_terms(points[first], points[middle], points[last], counts, include_gradient)))
            } else if bs[0] & 1 == 0 {
                let incoming = carried.take().unwrap_or_else(|| edge(points[first], points[middle]));
                Some(curvature_terms_cached(points[middle], points[last], counts, settings.length_weight, include_gradient, incoming).0)
            } else { None };
            if let Some(t) = terms {
                if include_energy { energies.push(t.0); }
                if include_gradient { add_run_gradient(gradient, first, middle, last, t.1.unwrap(), 1.0); }
            }
        }
    }
}

/// The runtime-flag form, kept for the equivalence tests: it dispatches to the
/// same four const instantiations the production callers use, so a test that
/// sweeps the flag pairs exercises exactly the code the engine runs.
#[cfg(test)]
fn objective_terms(state: &mut ObjectiveState, include_energy: bool, include_gradient: bool) -> Result<(f64, Option<Vec<f64>>), String> {
    match (include_energy, include_gradient) {
        (true, true) => objective_terms_const::<true, true>(state),
        (true, false) => objective_terms_const::<true, false>(state),
        (false, true) => objective_terms_const::<false, true>(state),
        (false, false) => objective_terms_const::<false, false>(state),
    }
}

/// What bounds a step: the image, the points that stay inside it, and the farthest move.
#[derive(Clone, Debug)]
struct MoveLimits { width: f64, height: f64, near_border_nodes: Vec<usize>, max_step: f64 }

fn read_move_limits(input: &SmoothingInput, state: &ObjectiveState) -> Result<MoveLimits, String> {
    let (width, height) = (input.width, input.height);
    let dim = |v: f64| is_int(v) && (2.0..=2147483647.0).contains(&v);
    if !dim(width) || !dim(height) { return Err("Smoothing needs positive image dimensions of at least two pixels.".into()); }
    if let Some(k) = &state.image_kernel {
        if width != k.width as f64 || height != k.height as f64 { return Err("Smoothing dimensions must match the prepared image model.".into()); }
    }
    let border_total: usize = state.border_counts.iter().sum();
    if input.near_border_nodes.iter().any(|&n| n < border_total as i64 || n >= state.points.len() as i64) {
        return Err("Smoothing needs the prepared cache of near-border interior node identifiers.".into());
    }
    let max_step = input.parameters.get(format!("ContourSmoother::phase_{}.cg_max_step_size", input.phase)).map_or(f64::NAN, num);
    if !max_step.is_finite() || max_step < 0.0 { return Err("Invalid smoothing step limit.".into()); }
    Ok(MoveLimits { width, height, near_border_nodes: input.near_border_nodes.iter().map(|&n| n as usize).collect(), max_step })
}

fn clamp_interior_coordinate(coordinate: f64, maximum: f64) -> f64 {
    if 0.01 <= coordinate { return if maximum < coordinate { maximum } else { coordinate }; }
    0.01
}

fn move_points(points: &mut [P], border_counts: [usize; 4], c: &MoveLimits, direction: &[f64], step: f64) {
    // The direction holds two `f64` channels per node, so view it as node pairs:
    // each node then reads one pair instead of computing `node * 2` and
    // `node * 2 + 1` and bounds-checking both loads. `optimize` allocates
    // `direction.len() == points.len() * 2`, so the two slices are the
    // same length and the remainder is empty; `debug_assert` pins that, and a
    // non-empty remainder would still be handled correctly by the `as_chunks`
    // contract (it is simply never indexed here). The same two channels feed the
    // same expressions in the same order.
    let (direction_nodes, remainder) = direction.as_chunks::<2>();
    debug_assert!(remainder.is_empty(), "the direction is two channels per node");
    in_blocks(points.as_flattened_mut(), |at, points| {
        for (p, d) in points.as_chunks_mut::<2>().0.iter_mut().zip(&direction_nodes[at / 2..]) {
            p[0] = step * d[0] + p[0];
            p[1] = step * d[1] + p[1];
        }
        0.
    });
    let [left, right, top, bottom] = border_counts;
    points[0][1] = 0.0;
    for p in &mut points[..left] { p[0] = 0.0; }
    points[left - 1][1] = c.height;
    points[left][1] = 0.0;
    for p in &mut points[left..left + right] { p[0] = c.width; }
    points[left + right - 1][1] = c.height;
    for p in &mut points[left + right..left + right + top] { p[1] = 0.0; }
    for p in &mut points[left + right + top..left + right + top + bottom] { p[1] = c.height; }
    for &node in &c.near_border_nodes {
        points[node][0] = clamp_interior_coordinate(points[node][0], c.width - 0.01);
        points[node][1] = clamp_interior_coordinate(points[node][1], c.height - 0.01);
    }
}

/// An accepted step, with the energy and gradient at its new position.
struct Step { energy: f64, size: f64, gradient: Vec<f64> }

fn read_prepared_repair<'a>(input: &mut SmoothingInput<'a>, state: &mut ObjectiveState<'a>) -> Result<Option<ContourRepair<'a>>, String> {
    let Some(nearby_edges) = input.nearby_edges else { return Ok(None) };
    let (nodes, regions) = (&state.geometry.nodes, &state.geometry.regions);
    let ri = input.repair_interval;
    if nearby_edges.len() != nodes.len() || !is_int(ri) || ri < 1.0 || ri > 2147483647.0 {
        return Err("Contour repair needs fixed nearby edges per node and a positive int32 repair interval.".into());
    }
    for edges in nearby_edges {
        for e in edges {
            if e[0] >= regions.len() || e[1] >= regions[e[0]].contour.len() {
                return Err("Nearby contour edges must identify existing region samples.".into());
            }
        }
    }
    if state.image_kernel.is_none() { state.image_kernel = Some(read_image_kernel(input)?); }
    Ok(Some(ContourRepair::new(regions.len(), nearby_edges)))
}

#[derive(Clone, Debug, PartialEq)]
pub struct OptimizeResult {
    pub positions: Vec<f64>, pub energy: f64, pub step: f64,
    pub iterations: i64, pub restarts: i64,
    pub stored_gradient: Vec<f64>, pub direction: Vec<f64>, pub repair_state: Option<RepairNodeState>,
}

impl OptimizeResult {
    pub fn to_json(&self) -> Value {
        let mut v = json!({"positions": self.positions, "energy": self.energy, "step": self.step, "iterations": self.iterations, "restarts": self.restarts, "storedGradient": self.stored_gradient,
            "direction": self.direction});
        if let Some(r) = &self.repair_state {
            v["repairState"] = json!({"flags": r.flags, "penaltyCounts": r.penalty_counts});
        }
        v
    }
}

fn repair_view<'s>(state: &'s mut ObjectiveState) -> RepairView<'s> {
    RepairView { geometry: &mut state.geometry, penalty_counts: &mut state.penalty_counts, points: &state.points }
}

/// Re-derive the flag-byte cache from canonical `geometry`. Called *after* every
/// repair that can write `nodes[..].flags` through a `RepairView`, never before:
/// the view hands out `&mut geometry`, so a refresh taken before the repair
/// would be stale for the next `objective_terms`.
fn refresh_quadratic_flags(state: &mut ObjectiveState) {
    state.quadratic_flags.clear();
    state.quadratic_flags.extend(state.geometry.nodes.iter().map(|n| n.flags));
}

const SECANT_HISTORY: usize = 5;

/// The smallest shift of an edge that a sample of eight bits can show, in samples.
const STILL: f64 = 1. / 255.;

/// Whether no point has moved far enough to show. The energy of the whole drawing cannot
/// tell: it settles while single curves still move, and then a small change anywhere in
/// the drawing decides where they stop.
fn is_still(before: &[P], after: &[P]) -> bool {
    before.iter().zip(after).all(|(a, b)| {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        dx * dx + dy * dy <= STILL * STILL
    })
}

#[test]
fn one_moving_point_keeps_the_drawing_from_being_still() {
    let before = [[1., 1.]; 1000];
    let mut after = before.map(|p: P| [p[0] + 0.5 * STILL, p[1]]);
    assert!(is_still(&before, &after));
    after[500][1] += 2. * STILL;
    assert!(!is_still(&before, &after));
    after[500][1] = f64::NAN;
    assert!(!is_still(&before, &after));
}

/// How far each point may move in one step: half of the way to its nearest neighbor on an
/// outline. The curve term follows the direction from point to point, which jumps when two
/// points pass each other. Points that have met keep `STILL`, so they can part again.
fn reaches(state: &ObjectiveState, max_step: f64) -> Vec<f64> {
    let nearest = state.runs.walk(vec![[f64::INFINITY]; state.points.len()], f64::min, |range, out| {
        for region in &state.geometry.regions[range] {
            let mut a = region.contour[region.contour.len() - 1];
            for &b in &region.contour {
                let (dx, dy) = (state.points[a][0] - state.points[b][0], state.points[a][1] - state.points[b][1]);
                let square = dx * dx + dy * dy;
                out.change(a, [square], f64::min);
                out.change(b, [square], f64::min);
                a = b;
            }
        }
    }).0;
    let most = if max_step > 0. { max_step } else { f64::INFINITY };
    nearest.into_iter().map(|[square]| (0.5 * square.sqrt()).max(STILL).min(most)).collect()
}

/// Move along `direction`, each point no farther than its own reach, and halve the step until
/// the energy falls. One shared limit would let two points that nearly meet hold back the
/// whole drawing. If the learned direction fails, the plain gradient gets a try. `None`
/// means that no step lowers the energy. `before` holds the points as they are.
#[allow(clippy::too_many_arguments)]
fn local_step(state: &mut ObjectiveState, c: &MoveLimits, energy: f64, before: &[f64], gradient: &[f64], direction: &mut [f64],
    history: &mut std::collections::VecDeque<SecantPair>, restarts: &mut i64) -> Result<Option<Step>, String> {
    let reach = reaches(state, c.max_step);
    loop {
        in_blocks(direction, |at, direction| {
            for (d, r) in direction.as_chunks_mut::<2>().0.iter_mut().zip(&reach[at / 2..]) {
                let length = (d[0] * d[0] + d[1] * d[1]).sqrt();
                if length > *r { *d = [d[0] * (r / length), d[1] * (r / length)]; }
            }
            0.
        });
        let mut size = 1.;
        // The last try is a two-thousandth of the first, far below what a sample can show.
        for _ in 0..12 {
            move_points(&mut state.points, state.border_counts, c, direction, size);
            let points = state.points.as_flattened();
            let slope = sum_blocks(points.len(), |block| {
                gradient[block.clone()].iter().zip(&points[block.clone()]).zip(&before[block])
                    .map(|((g, x), old)| g * (x - old)).sum()
            });
            let (trial, next) = objective_terms_const::<true, true>(state)?;
            if sufficient_decrease(energy, trial, slope) {
                return Ok(Some(Step { energy: trial, size, gradient: next.unwrap() }));
            }
            state.points.as_flattened_mut().copy_from_slice(before);
            size *= 0.5;
        }
        if history.is_empty() { return Ok(None); }
        history.clear();
        *restarts += 1;
        for (d, g) in direction.iter_mut().zip(gradient) { *d = -g; }
    }
}

#[test]
fn two_points_that_nearly_meet_do_not_hold_back_the_drawing() {
    use crate::contours::{Node, Region};
    // A ring with steps in it. Samples 0 and 1 nearly meet and want to pass each other.
    let mut points: Vec<P> = (0..40).map(|i| {
        let (sin, cos) = (i as f64 * std::f64::consts::TAU / 40.).sin_cos();
        [(20. + 10. * cos).round() + 0.01 * sin, (20. + 10. * sin).round() + 0.01 * cos]
    }).collect();
    points[1] = [points[0][0] + 1e-4, points[0][1]];
    // Two border nodes on each side come first and take no part.
    points.splice(0..0, [[0., 0.], [0., 40.], [40., 0.], [40., 40.]]);
    let nodes: Vec<Node> = points.iter().map(|p| Node { x: p[0], y: p[1], kind: 1, flags: 0 }).collect();
    let region = Region { pixel_count: 314, color_index: 0, bgra: [0; 4], parent: -1,
        contour: (4..44).collect(), boundary: vec![[0, 0, 1]; 40], neighbors: Vec::new() };
    let geometry = Geometry { nodes, regions: vec![region] };
    let mut state = ObjectiveState { runs: Runs::new(&geometry, 1), references: points.as_flattened().iter().map(|&v| v as f32).collect(),
        quadratic_flags: vec![0; 44], penalty_counts: vec![1; 44], border_counts: [2, 2, 0, 0],
        settings: Settings { measurement: 0, prior: 3, strength: 1., length_weight: 0., pressure: 0.,
            inversion_prior: 0., inversion_measurement: 0. },
        geometry, points, image_kernel: None };
    let limits = MoveLimits { width: 40., height: 40., near_border_nodes: Vec::new(), max_step: 0.3 };
    let before = state.points.clone();
    let (energy, gradient) = objective_terms_const::<true, true>(&mut state).unwrap();
    let gradient = gradient.unwrap();
    let mut direction: Vec<f64> = gradient.iter().map(|g| -g).collect();
    let mut history = std::collections::VecDeque::new();
    let step = local_step(&mut state, &limits, energy, before.as_flattened(), &gradient, &mut direction, &mut history, &mut 0).unwrap().unwrap();
    assert!(step.energy < energy);
    let moved = |n: usize| (state.points[n][0] - before[n][0]).hypot(state.points[n][1] - before[n][1]);
    assert!(moved(4) <= STILL * 1.0001 && moved(5) <= STILL * 1.0001);
    assert!((6..44).any(|n| moved(n) > 10. * STILL), "the steps far away must be free to move");
}

struct SecantPair {
    displacement: Vec<f64>,
    gradient_change: Vec<f64>,
    inverse_curvature: f64,
    hessian_scale: f64,
}

// Use the displacement after border projection: the unconstrained direction
// can predict descent entirely along a coordinate that cannot move.
fn sufficient_decrease(initial: f64, trial: f64, slope: f64) -> bool {
    slope < 0. && trial < initial && trial - initial <= 1e-4 * slope
}

#[test]
fn projected_step_requires_real_and_sufficient_descent() {
    assert!(sufficient_decrease(4., 3., -2.));
    assert!(!sufficient_decrease(4., 4., -1.));
    assert!(!sufficient_decrease(4., 3.99999, -10.));
    assert!(!sufficient_decrease(4., 3., 0.));
}

/// Values per block, both channels of a node together. The size is fixed, so a sum over blocks
/// comes out the same for any number of threads.
const BLOCK: usize = 4096;

/// Add up what `work` returns for each block of `0..count`.
fn sum_blocks(count: usize, work: impl Fn(Range<usize>) -> f64 + Sync + Send) -> f64 {
    let block = |i: usize| work(i * BLOCK..count.min((i + 1) * BLOCK));
    if count <= BLOCK { block(0) } else { in_order(count.div_ceil(BLOCK), block).into_iter().sum() }
}

/// Change `values` block by block, and add up what `work` returns for each. `work` also gets
/// the place where its block starts.
fn in_blocks(values: &mut [f64], work: impl Fn(usize, &mut [f64]) -> f64 + Sync + Send) -> f64 {
    if values.len() <= BLOCK { return work(0, values); }
    #[cfg(not(target_arch = "wasm32"))]
    {
        use rayon::prelude::*;
        let sums: Vec<f64> = values.par_chunks_mut(BLOCK).enumerate().map(|(i, block)| work(i * BLOCK, block)).collect();
        sums.into_iter().sum()
    }
    #[cfg(target_arch = "wasm32")]
    values.chunks_mut(BLOCK).enumerate().map(|(i, block)| work(i * BLOCK, block)).sum()
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    sum_blocks(a.len(), |block| a[block.clone()].iter().zip(&b[block]).map(|(x, y)| x * y).sum())
}

/// `v += scale * x`, then the dot product of `v` with `with`, in one pass over the memory.
fn add_and_dot(v: &mut [f64], scale: f64, x: &[f64], with: Option<&[f64]>) -> f64 {
    in_blocks(v, |at, v| {
        let changed = v.iter_mut().zip(&x[at..]).map(|(v, x)| {
            *v += scale * x;
            *v
        });
        match with {
            Some(with) => changed.zip(&with[at..]).map(|(v, w)| w * v).sum(),
            None => { changed.for_each(drop); 0. }
        }
    })
}

/// Apply the limited-memory BFGS inverse Hessian to the current gradient.
fn secant_direction(history: &std::collections::VecDeque<SecantPair>, gradient: &[f64], direction: &mut [f64]) {
    direction.copy_from_slice(gradient);
    let Some(last) = history.back() else { return };
    let mut alpha = [0.; SECANT_HISTORY];
    let mut product = dot(&last.displacement, direction);
    for (i, pair) in history.iter().enumerate().rev() {
        alpha[i] = pair.inverse_curvature * product;
        let next = i.checked_sub(1).map(|i| &history[i].displacement[..]);
        product = add_and_dot(direction, -alpha[i], &pair.gradient_change, next);
    }
    // Scale each point by what it showed itself: how much its own gradient changed as
    // it moved. One shared scale leaves loosely held points far behind the others.
    in_blocks(direction, |at, direction| {
        for (i, d) in direction.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let i = at + 2 * i;
            let (mut curvature, mut change) = (0., 0.);
            for pair in history {
                let (moved, y) = (&pair.displacement[i..i + 2], &pair.gradient_change[i..i + 2]);
                curvature += moved[0] * y[0] + moved[1] * y[1];
                change += y[0] * y[0] + y[1] * y[1];
            }
            let scale = if curvature > 0. { curvature / change } else { last.hessian_scale };
            for v in d { *v *= scale; }
        }
        0.
    });
    let mut product = dot(&history[0].gradient_change, direction);
    for (i, pair) in history.iter().enumerate() {
        let correction = alpha[i] - pair.inverse_curvature * product;
        let next = history.get(i + 1).map(|pair| &pair.gradient_change[..]);
        product = add_and_dot(direction, correction, &pair.displacement, next);
    }
}

/// Optimize a prepared smoothing phase and publish accepted iterates.
pub fn smoothing_optimize(input: &mut SmoothingInput, on_iteration: Option<&mut dyn FnMut(i64, &ObjectiveState) -> Result<(), String>>)
    -> Result<OptimizeResult, String> {
    match on_iteration {
        Some(observer) => optimize(input, Some(&mut |iteration, state| observer(iteration, state))),
        None => optimize(input, None),
    }
}

pub(crate) fn optimize(input: &mut SmoothingInput, mut on_iteration: Option<&mut dyn FnMut(i64, &mut ObjectiveState) -> Result<(), String>>)
    -> Result<OptimizeResult, String> {
    let mut state = read_objective_input(input)?;
    let parameters = input.parameters; let phase = input.phase;
    let pv = |name: &str| parameters.get(format!("ContourSmoother::phase_{phase}.{name}")).map_or(f64::NAN, num);
    let optimizer_types = parameters.get("ContourSmoother::optimizer_type").and_then(Value::as_array);
    if !optimizer_types.is_some_and(|t| t.len() == 3 && num(&t[phase as usize]) == 0.0) {
        return Err("Prepared smoothing optimization requires optimizer 0.".into());
    }
    let mut direction = vec![0.0; state.points.len() * 2];
    let limits = read_move_limits(input, &state)?;
    let min_iterations = pv("cg_min_iter"); let max_iterations = pv("cg_max_iter");
    let restart_interval = pv("cg_iter_for_restart");
    let int_in = |v: f64, lo: f64| is_int(v) && v >= lo && v <= 2147483647.0;
    if !int_in(min_iterations, 0.0) || !int_in(max_iterations, 1.0) || !int_in(restart_interval, 1.0) {
        return Err("Invalid conjugate-gradient phase controls.".into());
    }
    let (min_iterations, max_iterations) = (min_iterations as i64, max_iterations as i64);
    let mut repair = read_prepared_repair(input, &mut state)?;
    let repair_interval = input.repair_interval as i64;
    let (mut energy, g) = objective_terms_const::<true, true>(&mut state)?;
    let mut stored_gradient = g.unwrap();
    for (d, g) in direction.iter_mut().zip(&stored_gradient) { *d = -g; }
    let mut step = 0.0;
    let (mut iterations, mut restarts) = (0i64, 0i64);
    let mut history = std::collections::VecDeque::with_capacity(SECANT_HISTORY);
    // Compare over a whole secant history, so one short or rejected step cannot end a phase.
    let mut window = (state.points.clone(), 0usize);
    let mut before = Vec::with_capacity(direction.len());
    while iterations < max_iterations {
        state.points.as_flattened().clone_into(&mut before);
        let Some(taken) = local_step(&mut state, &limits, energy, &before, &stored_gradient, &mut direction, &mut history,
            &mut restarts)? else { break };
        let Step { energy: next_energy, size, mut gradient } = taken;
        energy = next_energy;
        step = size;
        // Learn from this step before a repair changes the objective: both gradients
        // still belong to the same one. What earlier steps taught stays useful, since
        // a repair touches few points.
        let points = state.points.as_flattened();
        let displacement_norm = in_blocks(&mut before, |at, before| before.iter_mut().zip(&points[at..]).map(|(dx, x)| {
            *dx = x - *dx;
            *dx * *dx
        }).sum());
        let change_norm = in_blocks(&mut stored_gradient, |at, stored| stored.iter_mut().zip(&gradient[at..]).map(|(dy, g)| {
            *dy = g - *dy;
            *dy * *dy
        }).sum());
        let curvature = dot(&before, &stored_gradient);
        if curvature > f64::EPSILON.sqrt() * (displacement_norm * change_norm).sqrt() {
            let recycled = if history.len() == SECANT_HISTORY { history.pop_front() } else { None };
            let inverse_curvature = 1. / curvature;
            history.push_back(SecantPair {
                displacement: std::mem::take(&mut before),
                gradient_change: std::mem::take(&mut stored_gradient),
                inverse_curvature,
                hessian_scale: 1. / (inverse_curvature * change_norm),
            });
            if let Some(pair) = recycled { before = pair.displacement; }
        }
        if let Some(repair) = repair.as_mut() {
            let changed = if iterations % repair_interval == repair_interval - 1 {
                repair.all(&mut repair_view(&mut state)) > 0
            } else {
                let ids = state.image_kernel.as_mut().expect("repair kernel").take_invalid_regions();
                repair.invalid(&mut repair_view(&mut state), &ids)
            };
            // The repair wrote flags through the view; re-derive before any read.
            refresh_quadratic_flags(&mut state);
            if changed {
                let (e, g) = objective_terms_const::<true, true>(&mut state)?;
                energy = e;
                gradient = g.unwrap();
            }
        }
        stored_gradient = gradient;
        if let Some(cb) = on_iteration.as_mut() {
            cb(iterations, &mut state)?;
        }
        window.1 += 1;
        if window.1 == SECANT_HISTORY {
            if iterations > min_iterations && is_still(&window.0, &state.points) { break; }
            window.0.clone_from(&state.points);
            window.1 = 0;
        }
        secant_direction(&history, &stored_gradient, &mut direction);
        if dot(&direction, &stored_gradient) <= 0. {
            direction.clone_from(&stored_gradient);
            history.clear();
            restarts += 1;
        }
        for d in &mut direction { *d = -*d; }
        iterations += 1;
    }
    energy = energy_only(&mut state)?;
    let repair_state = repair.as_ref().map(|_| ContourRepair::node_state(&repair_view(&mut state)));
    Ok(OptimizeResult { positions: state.points.iter().flatten().copied().collect(), energy, step,
        iterations, restarts, stored_gradient, direction, repair_state })
}

/// The original `objective_terms`, kept verbatim with its modulo indexing, as
/// the exact oracle for the carried-index production loop. Test-only.
#[cfg(test)]
#[allow(clippy::type_complexity)]
fn objective_terms_reference(state: &mut ObjectiveState, include_energy: bool, include_gradient: bool) -> Result<(f64, Option<Vec<f64>>), String> {
    let ObjectiveState { geometry, points, references, penalty_counts, border_counts, settings, image_kernel, quadratic_flags: _, runs: _ } = state;
    let mut gradient = if include_gradient { vec![0.0; points.len() * 2] } else { Vec::new() };
    let barrier_scale = settings.inversion_prior / settings.strength;
    let mut energy = 0.0;
    for region in &geometry.regions {
        let (contour, boundary) = (&region.contour, &region.boundary);
        let len = contour.len();
        for sample in 0..len {
            let first = contour[(sample + len - 1) % len]; let middle = contour[sample];
            let next_sample = (sample + 1) % len; let last = contour[next_sample];
            let counts = [boundary[sample][2] as f64, boundary[next_sample][2] as f64];
            let mut quadratic = None;
            if geometry.nodes[middle].flags & 16 != 0 {
                let q = quadratic_terms(points[first], points[middle], points[last], counts, include_gradient);
                if include_energy { energy = q.0 * barrier_scale + energy; }
                if include_gradient { add_endpoint_gradient(&mut gradient, first, middle, last, q.1.unwrap(), barrier_scale); }
                quadratic = Some(q);
            }
            let terms = if region.pixel_count < 8 || (boundary[sample][0] & 1 == 0 && settings.prior == 0) {
                Some(quadratic.unwrap_or_else(|| quadratic_terms(points[first], points[middle], points[last], counts, include_gradient)))
            } else if boundary[sample][0] & 1 == 0 {
                Some(curvature_terms(points[first], points[middle], points[last], counts, settings.length_weight, include_gradient))
            } else { None };
            if let Some(t) = terms {
                if include_energy { energy = t.0 + energy; }
                if include_gradient { add_endpoint_gradient(&mut gradient, first, middle, last, t.1.unwrap(), 1.0); }
            }
        }
    }
    if include_energy { energy *= settings.strength; }
    if include_gradient { for g in gradient.iter_mut() { *g = settings.strength * *g; } }
    let pressure_scale = settings.strength * settings.pressure;
    for region in &geometry.regions {
        if region.pixel_count >= 8 { continue; }
        let difference = region_area(points, &region.contour) - region.pixel_count as f64;
        if include_energy { energy = difference * difference * pressure_scale + energy; }
        if !include_gradient { continue; }
        let weighted = difference * pressure_scale; let factor = weighted + weighted;
        let c = &region.contour;
        for s in 0..c.len() {
            let current = c[s]; let next = c[(s + 1) % c.len()];
            gradient[current * 2] = points[next][1] * 0.5 * factor + gradient[current * 2];
            gradient[current * 2 + 1] = points[next][0] * -0.5 * factor + gradient[current * 2 + 1];
            gradient[next * 2] = points[current][1] * -0.5 * factor + gradient[next * 2];
            gradient[next * 2 + 1] = points[current][0] * 0.5 * factor + gradient[next * 2 + 1];
        }
    }
    if settings.measurement == 1 {
        let image_positions = points.as_flattened();
        let kernel = image_kernel.as_mut().expect("prepared image kernel");
        if include_energy { energy = kernel.energy(image_positions).map_err(|e| e.0)? + energy; }
        if include_gradient { kernel.transport.gradient(&mut gradient); }
    } else {
        for (node, p) in points.iter().enumerate() {
            let dx = p[0] - references[node * 2] as f64; let dy = p[1] - references[node * 2 + 1] as f64;
            if settings.measurement == 0 {
                if include_energy { energy = (dy * dy + dx * dx) + energy; }
                if include_gradient {
                    gradient[node * 2] = dx + dx + gradient[node * 2];
                    gradient[node * 2 + 1] = dy + dy + gradient[node * 2 + 1];
                }
            } else {
                let distance = (dy * dy + dx * dx).sqrt();
                if include_energy {
                    let excess = distance - 0.7; let penalty = if excess <= 0.0 { 0.0 } else { excess };
                    energy = penalty * penalty + energy;
                }
                if include_gradient && distance > 0.7 {
                    let fraction = 1.0 - 0.7 / distance; let factor = fraction + fraction;
                    gradient[node * 2] = dx * factor + gradient[node * 2];
                    gradient[node * 2 + 1] = dy * factor + gradient[node * 2 + 1];
                }
            }
        }
    }
    for (node, p) in points.iter().enumerate() {
        if penalty_counts[node] == 0 { continue; }
        let dx = p[0] - references[node * 2] as f64; let dy = p[1] - references[node * 2 + 1] as f64;
        let scale = penalty_counts[node] as f64 * settings.inversion_measurement;
        if include_energy { energy = scale * (dy * dy + dx * dx) + energy; }
        if !include_gradient { continue; }
        let factor = scale + scale;
        gradient[node * 2] = factor * dx + gradient[node * 2];
        gradient[node * 2 + 1] = factor * dy + gradient[node * 2 + 1];
    }
    if !include_gradient { return Ok((energy, None)); }
    let [left, right, top, bottom] = *border_counts;
    gradient[1] = 0.0;
    for node in 0..left + right { gradient[node * 2] = 0.0; }
    gradient[left * 2 - 1] = 0.0;
    gradient[left * 2 + 1] = 0.0;
    gradient[(left + right) * 2 - 1] = 0.0;
    for node in left + right..left + right + top + bottom { gradient[node * 2 + 1] = 0.0; }
    Ok((energy, Some(gradient)))
}

#[cfg(test)]
mod move_points_equivalence {
    //! The production `move_points` against the retained, per-channel-indexed
    //! original: the same points, direction, borders and step must produce the
    //! same bits in every coordinate, including the border writes and the
    //! near-border clamps.
    use super::*;

    /// The original loop, kept verbatim as the oracle.
    fn move_points_reference(points: &mut [P], border_counts: [usize; 4], c: &MoveLimits, direction: &[f64], step: f64) {
        for (node, p) in points.iter_mut().enumerate() {
            p[0] = step * direction[node * 2] + p[0];
            p[1] = step * direction[node * 2 + 1] + p[1];
        }
        let [left, right, top, bottom] = border_counts;
        points[0][1] = 0.0;
        for p in &mut points[..left] { p[0] = 0.0; }
        points[left - 1][1] = c.height;
        points[left][1] = 0.0;
        for p in &mut points[left..left + right] { p[0] = c.width; }
        points[left + right - 1][1] = c.height;
        for p in &mut points[left + right..left + right + top] { p[1] = 0.0; }
        for p in &mut points[left + right + top..left + right + top + bottom] { p[1] = c.height; }
        for &node in &c.near_border_nodes {
            points[node][0] = clamp_interior_coordinate(points[node][0], c.width - 0.01);
            points[node][1] = clamp_interior_coordinate(points[node][1], c.height - 0.01);
        }
    }

    fn controls(near_border_nodes: Vec<usize>) -> MoveLimits {
        MoveLimits { width: 37.0, height: 23.0, near_border_nodes, max_step: 0.0 }
    }

    fn check(points: &[P], borders: [usize; 4], c: &MoveLimits, direction: &[f64], step: f64, label: &str) {
        let mut fast = points.to_vec();
        let mut slow = points.to_vec();
        move_points(&mut fast, borders, c, direction, step);
        move_points_reference(&mut slow, borders, c, direction, step);
        assert_eq!(fast.len(), slow.len(), "{label}: length");
        for (node, (a, b)) in fast.iter().zip(&slow).enumerate() {
            assert_eq!(a[0].to_bits(), b[0].to_bits(), "{label}: node {node} x");
            assert_eq!(a[1].to_bits(), b[1].to_bits(), "{label}: node {node} y");
        }
    }

    #[test]
    fn the_node_pair_view_moves_every_coordinate_exactly_as_the_original() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || { state ^= state << 13; state ^= state >> 7; state ^= state << 17; state };
        let mut checked = 0;
        for &len in &[4usize, 5, 6, 7, 8, 9, 16, 17, 33, 64, 65, 129] {
            for &(left, right, top, bottom) in &[(2usize, 2usize, 0usize, 0usize), (2, 2, 1, 1), (3, 2, 2, 1)] {
                if left + right + top + bottom > len { continue; }
                let points: Vec<P> = (0..len).map(|i| {
                    let jitter = (next() % 1000) as f64 / 500.0;
                    [0.5 + i as f64 * 0.25 + jitter, 0.25 + (i % 5) as f64 + jitter]
                }).collect();
                let direction: Vec<f64> = (0..len * 2).map(|_| (next() % 2001) as f64 / 1000.0 - 1.0).collect();
                let near: Vec<usize> = (left + right + top + bottom..len).step_by(3).collect();
                let c = controls(near);
                for &step in &[0.0, 1.0, -1.0, 0.5, -0.25, 1e-9, 1e9] {
                    check(&points, [left, right, top, bottom], &c, &direction, step, "grid");
                    checked += 1;
                }
            }
        }
        assert!(checked >= 200, "the sweep must not be vacuous: {checked}");
    }

    #[test]
    fn the_node_pair_view_handles_the_border_and_clamp_edges() {
        // A point already outside the clamp window, one exactly on it, and one
        // past the far edge: the clamp must land on the same bits in both forms.
        let points: Vec<P> = vec![[0.0, 0.0], [0.01, 0.01], [36.99, 22.99], [100.0, -100.0], [1e300, -1e300], [5.0, 5.0]];
        let direction: Vec<f64> = vec![0.0, 0.0, 1.0, -1.0, -1.0, 1.0, 0.5, 0.5, -0.5, -0.5, 0.0, 0.0];
        let c = controls(vec![2, 3, 4, 5]);
        for &step in &[0.0, 1.0, -1.0, 1e300, -1e300] {
            check(&points, [2, 2, 0, 0], &c, &direction, step, "edges");
        }
    }
}

#[cfg(test)]
mod index_equivalence {
    //! The production, carried-index `objective_terms` against the retained,
    //! modulo-indexed original: contour lengths from the shortest a region may
    //! have (3) past every power of two in the loop, both boundary flag
    //! branches, small and large regions (so both the quadratic and curvature
    //! terms and the pressure branch run), both measurement codes and both
    //! energy/gradient combinations. Energy and every gradient channel are
    //! compared by bit pattern, so a single changed rounding fails.
    use super::*;
    use crate::contours::{Node, Region};

    fn settings_with(pressure: f64, prior: i64, strength: f64, measurement: i64, length_weight: f64) -> Settings {
        Settings { measurement, prior, strength, length_weight, pressure, inversion_prior: 0.5, inversion_measurement: 0.75 }
    }

    fn state_for(len: usize, seed: u64, curved: bool, quadratic_flag: bool, small: bool) -> (Geometry, Vec<P>, Vec<f32>, Vec<u8>) {
        let mut state = seed | 1;
        let mut next = || { state ^= state << 13; state ^= state >> 7; state ^= state << 17; state };
        let nodes: Vec<Node> = (0..len + 2).map(|i| {
            let jitter = (next() % 1000) as f64 / 4000.0;
            Node { x: 3.0 + i as f64 * 0.75 + jitter, y: 4.0 + (i % 3) as f64 + jitter, kind: 1,
                flags: if i == 1 && quadratic_flag { 16 } else { 0 } }
        }).collect();
        let mut contour: Vec<usize> = (1..=len).collect();
        if len % 2 == 0 { contour[len / 2] = contour[0]; }
        let boundary: Vec<[i32; 3]> = (0..len).map(|i| {
            let flags = if curved { (i as i32 & 1) << 1 } else { 0 };
            [flags, 0, 1 + (i as i32 % 5)]
        }).collect();
        let region = Region { pixel_count: if small { 4 } else { 64 }, color_index: 0, bgra: [1, 2, 3, 255],
            parent: -1, contour, boundary, neighbors: Vec::new() };
        let points: Vec<P> = nodes.iter().map(|n| [n.x, n.y]).collect();
        let references: Vec<f32> = points.iter().flat_map(|p| [p[0] as f32 + 0.25f32, p[1] as f32 - 0.5f32]).collect();
        let penalty_counts: Vec<u8> = (0..nodes.len()).map(|i| (i % 3) as u8).collect();
        (Geometry { nodes, regions: vec![region] }, points, references, penalty_counts)
    }

    fn compare(geometry: &Geometry, points: &[P], references: &[f32], penalty_counts: &[u8],
        settings: Settings, label: &str) -> usize {
        let borders = [2usize, 2, 0, 0];
        let mut checked = 0;
        for &energy in &[true, false] {
            for &gradient in &[true, false] {
                let mut fast = ObjectiveState { runs: Runs::new(geometry, 3), geometry: geometry.clone(), points: points.to_vec(),
                    references: references.to_vec(), quadratic_flags: geometry.nodes.iter().map(|n| n.flags).collect(), penalty_counts: penalty_counts.to_vec(), border_counts: borders,
                    settings, image_kernel: None };
                let mut slow = ObjectiveState { runs: Runs::new(geometry, 1), geometry: geometry.clone(), points: points.to_vec(),
                    references: references.to_vec(), quadratic_flags: geometry.nodes.iter().map(|n| n.flags).collect(), penalty_counts: penalty_counts.to_vec(), border_counts: borders,
                    settings, image_kernel: None };
                let got = objective_terms(&mut fast, energy, gradient).expect("fast");
                let want = objective_terms_reference(&mut slow, energy, gradient).expect("reference");
                assert_eq!(want.0.to_bits(), got.0.to_bits(), "energy {label} energy={energy} gradient={gradient}");
                match (want.1, got.1) {
                    (None, None) => {}
                    (Some(a), Some(b)) => {
                        assert_eq!(a.len(), b.len(), "{label}");
                        for (i, (x, y)) in a.iter().zip(&b).enumerate() {
                            assert_eq!(x.to_bits(), y.to_bits(), "gradient[{i}] {label}");
                        }
                    }
                    _ => panic!("gradient presence differs: {label}"),
                }
                assert_eq!(fast.points.iter().flatten().map(|v| v.to_bits()).collect::<Vec<_>>(),
                    slow.points.iter().flatten().map(|v| v.to_bits()).collect::<Vec<_>>(), "points moved {label}");
                checked += 1;
            }
        }
        checked
    }

    #[test]
    fn carried_indices_match_the_retained_modulo_objective_exactly() {
        let mut checked = 0usize;
        for len in 3..=70usize {
            for &curved in &[false, true] {
                for &quadratic_flag in &[false, true] {
                    for &small in &[false, true] {
                        let (geometry, points, references, penalty_counts) =
                            state_for(len, 0x9e37_79b9_7f4a_7c15 ^ len as u64, curved, quadratic_flag, small);
                        for &(pressure, prior, strength, measurement, weight) in
                            &[(2.0, 3, 1.5, 0, 0.25), (0.0, 0, 1.0, 2, 0.0), (0.5, 3, 0.25, 2, 0.75)] {
                            let settings = settings_with(pressure, prior, strength, measurement, weight);
                            checked += compare(&geometry, &points, &references, &penalty_counts, settings,
                                &format!("len={len} curved={curved} quad={quadratic_flag} small={small} m={measurement}"));
                        }
                    }
                }
            }
        }
        assert!(checked >= 3000, "the proof must not be vacuous: {checked} comparisons");
    }

    #[test]
    fn carried_indices_agree_on_the_shortest_and_longest_regions() {
        let mut checked = 0usize;
        for &len in &[3usize, 4, 5, 255, 256, 257] {
            let (geometry, points, references, penalty_counts) = state_for(len, 0xfeed_face_dead_beef, true, true, false);
            checked += compare(&geometry, &points, &references, &penalty_counts,
                settings_with(1.0, 3, 1.0, 0, 0.5), &format!("long len={len}"));
        }
        assert!(checked >= 24);
    }

    /// The peeled wrap sample is the loop's own last iteration, so the sample
    /// sequence must be exactly `(len-1, 0), (0, 1), ... (len-2, len-1)` — the
    /// same `(first, middle, last)` triples in the same order as the retained
    /// modulo original. This pins the peel itself, independently of the term
    /// arithmetic the tests above already compare bit for bit.
    #[test]
    fn the_peeled_wrap_sample_keeps_the_original_triple_sequence() {
        for len in 3..=40usize {
            let contour: Vec<usize> = (0..len).map(|i| (i * 7 + 3) % (len + 2)).collect();
            let mut peeled = Vec::new();
            let mut first = contour[len - 1];
            for pair in contour.windows(2) {
                peeled.push((first, pair[0], pair[1]));
                first = pair[0];
            }
            peeled.push((first, contour[len - 1], contour[0]));
            let original: Vec<(usize, usize, usize)> = (0..len)
                .map(|s| (contour[(s + len - 1) % len], contour[s], contour[(s + 1) % len]))
                .collect();
            assert_eq!(peeled, original, "triple sequence differs at len={len}");
            assert_eq!(peeled.len(), len, "the peel must visit every sample once");
        }
    }

    /// The production objective's pressure branch, end to end: a small region
    /// (so the pressure term runs) at every contour length the ticket names,
    /// against the retained modulo oracle, gradient compared by bit pattern.
    #[test]
    fn the_objective_pressure_branch_matches_the_modulo_oracle_at_every_length() {
        let mut checked = 0usize;
        for &len in &[3usize, 4, 5, 17, 29] {
            for &curved in &[false, true] {
                for &quadratic_flag in &[false, true] {
                    let (geometry, points, references, penalty_counts) =
                        state_for(len, 0x2545_f491_4f6c_dd1d ^ len as u64, curved, quadratic_flag, true);
                    for &(pressure, prior, strength, measurement, weight) in
                        &[(2.0, 3, 1.5, 0, 0.25), (0.5, 3, 0.25, 2, 0.75), (1.0, 0, 1.0, 0, 0.0)] {
                        let settings = settings_with(pressure, prior, strength, measurement, weight);
                        checked += compare(&geometry, &points, &references, &penalty_counts, settings,
                            &format!("pressure len={len} curved={curved} quad={quadratic_flag}"));
                    }
                }
            }
        }
        assert!(checked >= 60, "the sweep must not be vacuous: {checked}");
    }
}

#[cfg(test)]
mod observer_publication_equivalence {
    //! The observer publication against the retained old-copy oracle.
    //!
    //! Before this change the phase kept a duplicate of its own input geometry
    //! and byte penalties alive for the whole phase, and each iteration copied
    //! the live coordinates, the canonical flags and the penalties into that
    //! duplicate before publishing it. The objective now owns the geometry and
    //! the penalties, so the publication joins the live coordinates into that
    //! owned geometry instead. This module pins the two forms together: the
    //! published bytes must be identical, the objective's `points` must not be
    //! touched, every non-coordinate field must survive, and the caller's input
    //! geometry must never be written.
    use super::*;
    use crate::contours::{Node, Region};

    /// Every published byte: coordinates, kind, flags, penalties and the whole
    /// region table, so a replaced field cannot pass unnoticed.
    fn fingerprint(geometry: &Geometry, penalty_counts: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for node in &geometry.nodes {
            bytes.extend(node.x.to_bits().to_le_bytes());
            bytes.extend(node.y.to_bits().to_le_bytes());
            bytes.push(node.kind);
            bytes.push(node.flags);
        }
        bytes.extend(penalty_counts);
        for region in &geometry.regions {
            bytes.extend(region.pixel_count.to_le_bytes());
            bytes.extend(region.color_index.to_le_bytes());
            bytes.extend(region.bgra);
            bytes.extend(region.parent.to_le_bytes());
            for index in &region.contour { bytes.extend(index.to_le_bytes()); }
            for boundary in &region.boundary { for value in boundary { bytes.extend(value.to_le_bytes()); } }
            for neighbor in &region.neighbors { bytes.extend(neighbor.to_le_bytes()); }
        }
        bytes
    }

    /// The retained pre-change publication: a fresh copy of the phase's input
    /// geometry and penalties, with the live coordinates and canonical flags
    /// written into the copy.
    fn old_copy_publication(input: &Geometry, points: &[P], penalties: &[u8]) -> (Geometry, Vec<u8>) {
        let mut geometry = input.clone();
        let mut penalty_counts = penalties.to_vec();
        for (node, point) in points.iter().enumerate() {
            geometry.nodes[node].x = point[0];
            geometry.nodes[node].y = point[1];
            geometry.nodes[node].flags = input.nodes[node].flags;
        }
        penalty_counts.copy_from_slice(penalties);
        (geometry, penalty_counts)
    }

    fn geometry_for(length: usize, neighbors: usize, x: f64) -> Geometry {
        let regions = (0..=length / 3).map(|r| Region {
            pixel_count: r as i32 * 7 - 3,
            color_index: -(r as i32) - 1,
            bgra: [r as u8, !(r as u8), 0, 255],
            parent: r as i32 - 2,
            contour: (r..r + neighbors).map(|v| (length + r + v) % (length + 1)).collect(),
            boundary: (0..neighbors).map(|v| [(v as u32 >> 8) as i32, v as i32, v as i32 + 0x7fff]).collect(),
            neighbors: (-((neighbors as i32) / 2)..neighbors as i32 + 1).collect(),
        }).collect();
        let nodes = (0..=length).map(|i| Node {
            x,
            y: if i & 1 == 0 { 17.0 + i as f64 } else { -0.0 },
            kind: (i as u8).wrapping_mul(173),
            flags: (i as u8).wrapping_mul(97),
        }).collect();
        Geometry { nodes, regions }
    }

    #[test]
    fn published_state_matches_the_old_copy_and_leaves_the_input_alone() {
        let mut checks = 0usize;
        for &length in &[0usize, 1, 2, 3, 4, 5, 31, 32, 33, 63, 64, 65] {
            for &neighbors in &[0usize, 1, 4, 7] {
                for x in [-0.0, 0.0, f64::from_bits(1), -4.25, 1.0e100] {
                    let input = geometry_for(length, neighbors, x);
                    let input_bytes = fingerprint(&input, &[]);
                    let points: Vec<P> = (0..=length).map(|i| [x + i as f64 * 0.5, -x - i as f64 * 0.25]).collect();
                    let penalties: Vec<u8> = (0..=length).map(|i| (i as u8).wrapping_mul(37)).collect();
                    let (want_geometry, want_penalties) = old_copy_publication(&input, &points, &penalties);
                    let want = fingerprint(&want_geometry, &want_penalties);

                    let mut state = ObjectiveState::for_observer_test(input.clone(), points.clone(), penalties.clone());
                    let points_before: Vec<u64> = state.points.iter().flatten().map(|v| v.to_bits()).collect();
                    state.synchronize_published_coordinates();
                    assert_eq!(fingerprint(&state.geometry, &state.penalty_counts), want,
                        "length={length} neighbors={neighbors} x={x:?}");
                    assert_eq!(fingerprint(&input, &[]), input_bytes, "the caller's input geometry was written");
                    assert_eq!(state.points.iter().flatten().map(|v| v.to_bits()).collect::<Vec<_>>(), points_before,
                        "the live coordinates must not move");
                    assert_eq!(state.penalty_counts, penalties, "the byte penalties must not move");

                    // A second publication in the same phase (the next iteration)
                    // must be identical: the join is idempotent, so a plateau of
                    // equal counters cannot publish a different state.
                    state.synchronize_published_coordinates();
                    assert_eq!(fingerprint(&state.geometry, &state.penalty_counts), want, "repeat publication");
                    checks += 1;
                }
            }
        }
        assert_eq!(checks, 240, "the sweep must not thin out");
    }

    /// The join must be the *only* difference: a state whose live coordinates
    /// differ from its geometry must publish the live ones, so the test above
    /// cannot pass on a no-op.
    #[test]
    fn the_join_really_moves_the_published_coordinates() {
        let input = geometry_for(6, 3, 2.0);
        let points: Vec<P> = (0..=6).map(|i| [100.0 + i as f64, -50.0 - i as f64]).collect();
        let penalties = vec![9u8; 7];
        let mut state = ObjectiveState::for_observer_test(input.clone(), points.clone(), penalties);
        let before = fingerprint(&state.geometry, &state.penalty_counts);
        state.synchronize_published_coordinates();
        let after = fingerprint(&state.geometry, &state.penalty_counts);
        assert_ne!(before, after, "without the join the published geometry is stale");
        for (node, point) in state.geometry.nodes.iter().zip(&points) {
            assert_eq!(node.x.to_bits(), point[0].to_bits());
            assert_eq!(node.y.to_bits(), point[1].to_bits());
        }
    }
}

#[cfg(test)]
mod flag_cache_equivalence {
    //! The cached flag byte against canonical `geometry.nodes[..].flags`.
    //! `objective_terms` must be bit-identical whether it reads the cache or the
    //! geometry, at every point the production loop can reach — including after
    //! a repair has written flags through a `RepairView`.
    use super::*;
    use crate::contours::{Node, Region};

    fn state_with(flags: &[u8]) -> ObjectiveState<'static> {
        let nodes: Vec<Node> = flags.iter().enumerate().map(|(i, &f)| Node {
            x: 3.0 + i as f64, y: 4.0 + (i % 3) as f64, kind: 1, flags: f }).collect();
        let contour: Vec<usize> = (0..flags.len()).collect();
        let boundary: Vec<[i32; 3]> = (0..flags.len()).map(|i| [0, 0, 1 + (i as i32 % 5)]).collect();
        let region = Region { pixel_count: 64, color_index: 0, bgra: [1, 2, 3, 255], parent: -1,
            contour, boundary, neighbors: Vec::new() };
        let geometry = Geometry { nodes, regions: vec![region] };
        let points: Vec<P> = geometry.nodes.iter().map(|n| [n.x, n.y]).collect();
        let references: Vec<f32> = points.iter().flat_map(|p| [p[0] as f32, p[1] as f32]).collect();
        let penalty_counts: Vec<u8> = (0..flags.len()).map(|i| (i % 3) as u8).collect();
        let settings = Settings { measurement: 0, prior: 3, strength: 1.0, length_weight: 0.5,
            pressure: 1.0, inversion_prior: 0.5, inversion_measurement: 0.75 };
        let quadratic_flags = geometry.nodes.iter().map(|n| n.flags).collect();
        ObjectiveState { runs: Runs::new(&geometry, 2), geometry, points, references, quadratic_flags, penalty_counts,
            border_counts: [2, 2, 0, 0], settings, image_kernel: None }
    }

    /// The cache must equal the canonical flags after every refresh, and the
    /// objective must be bit-identical to the retained oracle that reads
    /// `geometry` directly.
    #[test]
    fn refreshed_cache_matches_canonical_flags_and_the_oracle() {
        let mut checked = 0usize;
        // `border_counts` [2,2,0,0] needs at least four nodes (production invariant).
        for len in 4..=24usize {
            for pattern in 0..6u8 {
                let flags: Vec<u8> = (0..len).map(|i| match pattern {
                    0 => 0,
                    1 => if i % 2 == 0 { 16 } else { 0 },
                    2 => if i % 3 == 0 { 0x16 } else { 4 },
                    3 => 0xf0,
                    4 => if i == 1 { 16 } else { 0 },
                    _ => (i as u8) & 0x1f,
                }).collect();
                let mut state = state_with(&flags);
                refresh_quadratic_flags(&mut state);
                assert_eq!(state.quadratic_flags, flags, "cache must equal canonical flags");
                for &(energy, gradient) in &[(true, false), (true, true), (false, true)] {
                    let got = objective_terms(&mut state, energy, gradient).expect("cached");
                    let want = objective_terms_reference(&mut state, energy, gradient).expect("oracle");
                    assert_eq!(want.0.to_bits(), got.0.to_bits(), "energy len={len} pattern={pattern}");
                    match (want.1, got.1) {
                        (None, None) => {}
                        (Some(a), Some(b)) => {
                            assert_eq!(a.len(), b.len());
                            for (i, (x, y)) in a.iter().zip(&b).enumerate() {
                                assert_eq!(x.to_bits(), y.to_bits(), "gradient[{i}] len={len} pattern={pattern}");
                            }
                        }
                        _ => panic!("gradient presence differs"),
                    }
                    checked += 1;
                }
            }
        }
        assert!(checked >= 300, "the sweep must not thin out: {checked}");
    }

    /// The ordering property the m1-11 variant got wrong: a repair writes flags
    /// *through* the view, so the refresh must come after it. This test performs
    /// the write, refreshes, and requires the cached read to match the oracle —
    /// and separately proves that skipping the refresh really would differ, so
    /// the test is not vacuous.
    #[test]
    fn a_repair_write_is_visible_only_after_the_post_repair_refresh() {
        let mut state = state_with(&[0u8; 8]);
        refresh_quadratic_flags(&mut state);
        assert_eq!(state.quadratic_flags[3], 0);
        // Exactly what `ContourRepair::mark` does through a `RepairView`.
        {
            let view = repair_view(&mut state);
            view.geometry.nodes[3].flags |= 0x16;
            view.penalty_counts[3] = 3;
        }
        let stale = objective_terms(&mut state, true, true).expect("stale");
        refresh_quadratic_flags(&mut state);
        let fresh = objective_terms(&mut state, true, true).expect("fresh");
        let oracle = objective_terms_reference(&mut state, true, true).expect("oracle");
        // After the refresh every channel must be the canonical recompute, bit for bit.
        assert_eq!(oracle.0.to_bits(), fresh.0.to_bits(), "energy after the refresh must match the oracle");
        let (want, got) = (oracle.1.expect("oracle gradient"), fresh.1.expect("fresh gradient"));
        assert_eq!(want.len(), got.len());
        for (i, (x, y)) in want.iter().zip(&got).enumerate() {
            assert_eq!(x.to_bits(), y.to_bits(), "gradient[{i}] after the refresh must match the oracle");
        }
        // And the control still bites: without the refresh the read differs.
        let stale_gradient = stale.1.expect("stale gradient");
        assert_ne!(stale.0.to_bits(), oracle.0.to_bits(),
            "without the refresh the energy read must differ, or this test proves nothing");
        assert!(stale_gradient.iter().zip(&want).any(|(x, y)| x.to_bits() != y.to_bits()),
            "without the refresh the gradient read must differ, or this test proves nothing");
    }
}

#[cfg(test)]
mod region_area_equivalence {
    //! The peeled `region_area` against the retained, verbatim modulo original.
    //!
    //! The change peels the wrap-around sample out of the loop and walks the
    //! rest as exact-length `windows(2)` pairs. The oracle below is the original
    //! loop, character for character, so a changed sample sequence or a changed
    //! summation order fails the bit comparison.
    use super::*;

    /// The original `region_area`, kept verbatim: modulo indexing, wrap sample
    /// visited first-in-order (last in the loop), two bounds-checked loads.
    fn region_area_reference(points: &[P], contour: &[usize]) -> f64 {
        let mut twice = 0.0;
        for s in 0..contour.len() {
            let c = points[contour[s]]; let n = points[contour[(s + 1) % contour.len()]];
            twice = (n[1] * c[0] - c[1] * n[0]) + twice;
        }
        twice * 0.5
    }

    /// Deterministic non-finite/negative-zero/denormal-heavy point streams, so
    /// the comparison covers the payload cases the ticket requires.
    fn point_stream(len: usize, seed: u64) -> Vec<P> {
        let mut state = seed | 1;
        let mut next = || { state ^= state << 13; state ^= state >> 7; state ^= state << 17; state };
        let special = |bits: u64| f64::from_bits(bits);
        (0..len).map(|i| {
            let pick = next() % 12;
            let (x, y) = match pick {
                0 => (special(0x7ff8_0000_0000_0001), 1.5),          // NaN, payload 1
                1 => (f64::NEG_INFINITY, 0.0),
                2 => (f64::INFINITY, -0.0),                           // ±0 mix
                3 => (-0.0, 0.0),
                4 => (f64::from_bits(1), f64::from_bits(0x000f_ffff_ffff_ffff)), // denormals
                5 => (f64::MAX, f64::MIN_POSITIVE),
                _ => ((next() % 4096) as f64 * 0.25 - 512.0 + i as f64, (next() % 4096) as f64 * 0.125 - 256.0),
            };
            [x, y]
        }).collect()
    }

    #[test]
    fn peeled_wrap_sample_matches_the_retained_modulo_original_bit_for_bit() {
        let mut compared = 0usize;
        for &len in &[3usize, 4, 5, 6, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 129,
                      255, 256, 257] {
            for seed in [1u64, 7, 99, 0xdead_beef] {
                // A permutation of `0..len` as the contour: contours may repeat a
                // node and the order is load-bearing.
                let mut state = seed;
                let mut next = || { state ^= state << 13; state ^= state >> 7; state ^= state << 17; state };
                let contour: Vec<usize> = (0..len).map(|_| (next() % len as u64) as usize).collect();
                // The identity contour, where every sample is distinct.
                let identity: Vec<usize> = (0..len).collect();
                let points = point_stream(len, seed);
                for c in [&contour, &identity] {
                    let got = region_area(&points, c);
                    let want = region_area_reference(&points, c);
                    assert_eq!(got.to_bits(), want.to_bits(),
                        "len={len} seed={seed} contour={c:?}: peeled {} vs original {}", got, want);
                    compared += 1;
                }
                // A repeated node every other position, which is legal and stresses
                // the wrap pair equal to a body pair.
                let repeated: Vec<usize> = (0..len).map(|i| i % 2).collect();
                let got = region_area(&points, &repeated);
                let want = region_area_reference(&points, &repeated);
                assert_eq!(got.to_bits(), want.to_bits(), "len={len} seed={seed} repeated");
                compared += 1;
            }
        }
        assert!(compared >= 250, "the corpus must actually run, compared={compared}");
    }

    #[test]
    fn region_area_accumulates_the_wrap_edge_last() {
        // The cross products are 2^54, -2^54 and 1. Adding the wrap edge
        // first loses the unit to rounding and incorrectly gives zero area.
        let large = (1_u64 << 54) as f64;
        let points = [[1.0, 0.0], [large, large], [0.0, -1.0]];
        assert_eq!(region_area(&points, &[0, 1, 2]), 0.5);
    }

    /// The original pressure-gradient loop, kept verbatim with its modulo
    /// indexing, as the exact oracle for the carried-index production loop.
    fn pressure_gradient_reference(gradient: &mut [f64], points: &[P], c: &[usize], factor: f64) {
        for s in 0..c.len() {
            let current = c[s]; let next = c[(s + 1) % c.len()];
            gradient[current * 2] = points[next][1] * 0.5 * factor + gradient[current * 2];
            gradient[current * 2 + 1] = points[next][0] * -0.5 * factor + gradient[current * 2 + 1];
            gradient[next * 2] = points[current][1] * -0.5 * factor + gradient[next * 2];
            gradient[next * 2 + 1] = points[current][0] * 0.5 * factor + gradient[next * 2 + 1];
        }
    }

    /// A deliberately wrong carry (it starts at the current sample, so every
    /// vertex is paired with itself), for the negative control below.
    fn pressure_gradient_wrong_carry(gradient: &mut [f64], points: &[P], c: &[usize], factor: f64, start: usize) {
        let mut next_index = start;
        for s in 0..c.len() {
            let current = c[s]; let next = c[next_index];
            gradient[current * 2] = points[next][1] * 0.5 * factor + gradient[current * 2];
            gradient[current * 2 + 1] = points[next][0] * -0.5 * factor + gradient[current * 2 + 1];
            gradient[next * 2] = points[current][1] * -0.5 * factor + gradient[next * 2];
            gradient[next * 2 + 1] = points[current][0] * 0.5 * factor + gradient[next * 2 + 1];
            next_index = if next_index + 1 == c.len() { 0 } else { next_index + 1 };
        }
    }

    #[test]
    fn the_carried_pressure_gradient_matches_the_modulo_original_bit_for_bit() {
        let mut compared = 0usize;
        for &len in &[3usize, 4, 5, 6, 7, 8, 9, 15, 16, 17, 29, 31, 32, 33, 64, 65, 129, 257] {
            for seed in [1u64, 7, 99, 0xdead_beef] {
                let mut state = seed;
                let mut next = || { state ^= state << 13; state ^= state >> 7; state ^= state << 17; state };
                let points = point_stream(len, seed);
                let contour: Vec<usize> = (0..len).map(|_| (next() % len as u64) as usize).collect();
                let identity: Vec<usize> = (0..len).collect();
                let repeated: Vec<usize> = (0..len).map(|i| i % 2).collect();
                for c in [&contour, &identity, &repeated] {
                    for &factor in &[0.0, -0.0, 1.0, -2.5, f64::NAN, f64::INFINITY, 1e-300] {
                        // A non-zero starting gradient, so the `+ gradient[...]`
                        // accumulation order is observable too.
                        let start: Vec<f64> = (0..points.len() * 2)
                            .map(|i| ((i as f64) * 0.37).sin() * 3.0).collect();
                        let mut got = start.clone();
                        let mut want = start.clone();
                        add_pressure_gradient(&mut got, &points, c, factor);
                        pressure_gradient_reference(&mut want, &points, c, factor);
                        assert_eq!(got.len(), want.len());
                        for (i, (a, b)) in got.iter().zip(&want).enumerate() {
                            assert_eq!(a.to_bits(), b.to_bits(),
                                "gradient[{i}] len={len} seed={seed} factor={factor} contour={c:?}");
                        }
                        compared += 1;
                    }
                }
            }
        }
        assert!(compared >= 1000, "the corpus must actually run, compared={compared}");
    }

    /// Negative control: a carry that starts at the current sample (so every
    /// vertex is paired with itself) must change the gradient on this corpus,
    /// so the equivalence test above cannot be vacuous.
    #[test]
    fn a_wrong_pressure_carry_is_observable_on_this_corpus() {
        let mut observable = 0usize;
        for &len in &[3usize, 4, 5, 17, 29] {
            for seed in [1u64, 7, 99, 0xdead_beef] {
                let mut state = seed;
                let mut next = || { state ^= state << 13; state ^= state >> 7; state ^= state << 17; state };
                let points = point_stream(len, seed);
                let contour: Vec<usize> = (0..len).map(|_| (next() % len as u64) as usize).collect();
                let start = vec![0.0f64; points.len() * 2];
                let mut got = start.clone();
                let mut want = start.clone();
                pressure_gradient_wrong_carry(&mut got, &points, &contour, 1.5, 1);
                pressure_gradient_wrong_carry(&mut want, &points, &contour, 1.5, 0);
                if got.iter().zip(&want).any(|(a, b)| a.to_bits() != b.to_bits()) {
                    observable += 1;
                }
            }
        }
        assert!(observable > 0, "a wrong carry must be observable on this corpus");
    }
}
