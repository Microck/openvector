//! Keep fitted boundaries separate when their control handles move.
use crate::contour_fitting::FittedGeometry;
use lyon_geom::{Box2D, CubicBezierSegment, point};
use std::{
    collections::{HashMap, HashSet},
    sync::atomic::{AtomicBool, Ordering},
};

#[path = "curve_repair.rs"]
mod repair;
pub(crate) use repair::{damp_coordinates, repair_crossings, restrict_coordinates};

type Curve = CubicBezierSegment<f64>;
/// The smallest box holding both boxes. Box2D::union treats a zero-area box
/// as empty and drops it, but a horizontal or vertical segment has one, and
/// its extent still counts: for curve row indexing here, and for the bounds a
/// bounding-box gradient maps onto in the SVG writer.
pub(crate) fn hull(a: Box2D<f64>, b: Box2D<f64>) -> Box2D<f64> {
    Box2D::new(a.min.min(b.min), a.max.max(b.max))
}

fn cubic(p: &[f64; 8]) -> Curve {
    Curve {
        from: point(p[0], p[1]),
        ctrl1: point(p[2], p[3]),
        ctrl2: point(p[4], p[5]),
        to: point(p[6], p[7]),
    }
}

pub(super) fn in_sample_cells(p: &[f64; 8], samples: &[[f64; 2]]) -> bool {
    if !p.iter().all(|x| x.is_finite()) {
        return false;
    }
    let bounds = cubic(p).bounding_box();
    let lo = |k: usize| {
        samples
            .iter()
            .map(|v| v[k])
            .fold(f64::INFINITY, f64::min)
            .floor()
    };
    let hi = |k: usize| {
        samples
            .iter()
            .map(|v| v[k])
            .fold(f64::NEG_INFINITY, f64::max)
            .ceil()
    };
    bounds.min.x >= lo(0) && bounds.min.y >= lo(1) && bounds.max.x <= hi(0) && bounds.max.y <= hi(1)
}

fn loops(c: &Curve, old: &Curve) -> bool {
    if c.from == c.to {
        let orientation = |s: &Curve| (s.ctrl1 - s.from).cross(s.ctrl2 - s.from);
        return orientation(c) * orientation(old) <= 0.;
    }
    // A cubic is injective between successive extrema of a nonconstant
    // coordinate. Intersections between these pieces exclude shared ends.
    if c.from.x != c.to.x && c.is_x_monotonic() || c.from.y != c.to.y && c.is_y_monotonic() {
        return false;
    }
    if c.is_linear(0.) {
        return true;
    } // Nonmonotone straight segments retrace themselves.
    let mut parts = Vec::new();
    c.for_each_monotonic(&mut |part| parts.push(*part));
    parts
        .iter()
        .enumerate()
        .any(|(i, p)| parts[..i].iter().any(|q| intersects(p, q)))
}

fn intersects(a: &Curve, b: &Curve) -> bool {
    interior_contact(a, b, 0)
}

// Lyon excludes coincident arcs and collinear overlaps. Subdivision can
// also put a crossing at a new endpoint whose control box just touches
// a line. Check endpoints at every depth.
fn interior_contact(a: &Curve, b: &Curve, depth: u32) -> bool {
    if a == b || *a == b.flip() {
        return true;
    }
    let (a_linear, b_linear) = (a.is_linear(0.), b.is_linear(0.));
    for (line, other, linear, other_linear) in
        [(a, b, a_linear, b_linear), (b, a, b_linear, a_linear)]
    {
        if !linear {
            continue;
        }
        let direction = line.to - line.from;
        let on_line = |p| direction.cross(p - line.from) == 0.;
        let along = |p: lyon_geom::Point<f64>| {
            if direction.x.abs() >= direction.y.abs() {
                p.x
            } else {
                p.y
            }
        };
        let (lo, hi) = (
            along(line.from).min(along(line.to)),
            along(line.from).max(along(line.to)),
        );
        for p in [other.from, other.to] {
            if on_line(p) && lo < along(p) && along(p) < hi {
                return true;
            }
        }
        if other_linear && on_line(other.from) && on_line(other.to) {
            let (c, d) = (along(other.from), along(other.to));
            return lo.max(c.min(d)) < hi.min(c.max(d));
        }
    }
    // Separate the known join before solving for other intersections.
    let (a, b) = if a.from == b.from {
        (*a, *b)
    } else if a.from == b.to {
        (*a, b.flip())
    } else if a.to == b.from {
        (a.flip(), *b)
    } else if a.to == b.to {
        (a.flip(), b.flip())
    } else {
        return !a.cubic_intersections_t(b).is_empty();
    };
    let rays = |s: &Curve| [s.ctrl1 - s.from, s.ctrl2 - s.from, s.to - s.from];
    let (u, v) = (rays(&a), rays(&b));
    let tangent = |r: &[lyon_geom::Vector<f64>; 3]| {
        r.iter()
            .find(|&&v| v != lyon_geom::Vector::zero())
            .map(|v| v.normalize())
    };
    let (Some(i), Some(j)) = (tangent(&u), tangent(&v)) else {
        return false;
    };
    let axis = i - j;
    // A Bézier interior lies strictly in its control half-plane if at least
    // one control lies strictly inside it. Check the far endpoints as well.
    let separates = |r: &[lyon_geom::Vector<f64>; 3], axis: lyon_geom::Vector<f64>| {
        r[2].dot(axis) > 0. && r[..2].iter().all(|v| v.dot(axis) >= 0.)
    };
    if separates(&u, axis) && separates(&v, -axis) {
        return false;
    }
    if depth == f64::MANTISSA_DIGITS {
        // Reject the move if subdivision could not separate the control hulls.
        return true;
    }
    let (a0, a1) = a.split(0.5);
    let (b0, b1) = b.split(0.5);
    if [b.from, b0.to, b.to].contains(&a0.to) || [a.from, a.to].contains(&b0.to) {
        return true;
    }
    interior_contact(&a0, &b0, depth + 1)
        || interior_contact(&a0, &b1, depth + 1)
        || interior_contact(&a1, &b0, depth + 1)
        || interior_contact(&a1, &b1, depth + 1)
}

/// Contours of a single paint level can have holes but cannot cross. Use
/// their saved coordinates because rounding can change a near contact.
pub(super) fn crossing_arcs(rings: &[crate::paint_layers::Ring]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut hits = Vec::new();
    for (r, ring) in rings.iter().enumerate() {
        let mut start = ring.last().unwrap();
        for (i, end) in ring.iter().enumerate() {
            let &[a, b, c, d, x, y] = end;
            let arc = cubic(&[start[4], start[5], a, b, c, d, x, y].map(|v| v as f64));
            start = end;
            if arc.from == arc.to && arc.ctrl1 == arc.to && arc.ctrl2 == arc.to {
                continue;
            }
            if loops(&arc, &arc) {
                hits.push((r, i));
            }
            spans.push((arc.fast_bounding_box(), arc, (r, i)));
        }
    }
    spans.sort_unstable_by(|a, b| a.0.min.x.total_cmp(&b.0.min.x));
    for (index, (a, c, j)) in spans.iter().enumerate() {
        for (b, d, k) in &spans[index + 1..] {
            if b.min.x > a.max.x {
                break;
            }
            // Adjacent arcs share an end and a start. Two departures
            // from one vertex in the same ring pinch the contour.
            if b.min.y <= a.max.y
                && a.min.y <= b.max.y
                && (j.0 == k.0 && c.from == d.from || intersects(c, d))
            {
                hits.extend([*j, *k]);
            }
        }
    }
    hits.sort_unstable();
    hits.dedup();
    hits
}

struct Edge {
    old: Curve,
    new: Option<(usize, Curve)>,
    bounds: Box2D<f64>,
    first_row: usize,
}

/// Test the proposal against both possible positions of each neighbor. A
/// rejection elsewhere therefore cannot invalidate an accepted correction.
pub(super) fn retain_disjoint(
    g: &mut FittedGeometry,
    original: &[[f64; 8]],
    height: usize,
    cancel: &AtomicBool,
) {
    // Rounding a handle and an unrelated endpoint to hundredths can turn a
    // near miss into a crossing. Check what the document actually saves.
    let mut cache = HashMap::new();
    let rounded = check_positions(g, original, height, 1., cancel, Some).and_then(|()| {
        check_positions(g, original, height, 100., cancel, |value| {
            *cache.entry(value.to_bits()).or_insert_with(|| {
                crate::decimal_format::stream_hundredths(value).map(|v| v as f64)
            })
        })
    });
    if rounded.is_none() {
        for (curve, &baseline) in g.cubics.iter_mut().zip(original) {
            curve.points = baseline;
        }
    }
}

fn check_positions(
    g: &mut FittedGeometry,
    original: &[[f64; 8]],
    height: usize,
    units: f64,
    cancel: &AtomicBool,
    mut coordinate: impl FnMut(f64) -> Option<f64>,
) -> Option<()> {
    if g.cubics.iter().zip(original).all(|(c, b)| c.points == *b) {
        return Some(());
    }
    let mut project = |mut c: Curve| {
        for p in [&mut c.from, &mut c.ctrl1, &mut c.ctrl2, &mut c.to] {
            p.x = coordinate(p.x)?;
            p.y = coordinate(p.y)?;
        }
        Some(c)
    };
    let rejected = rejected_moves(g, height, units, |index, curve| {
        let current = project(curve).ok_or(())?;
        if let Some(i) = index && g.cubics[i].points != original[i] {
            Ok((project(cubic(&original[i])).ok_or(())?, Some(current)))
        } else {
            Ok((current, None))
        }
    }, || if cancel.load(Ordering::Relaxed) { Err(()) } else { Ok(()) }).ok()?;
    for (i, curve) in g.cubics.iter_mut().enumerate() {
        if rejected[i] {
            curve.points = original[i];
        }
    }
    Some(())
}

/// Compare each proposed curve with both positions of every adjacent edge.
/// Straight edges have no cubic index and participate as fixed obstacles.
pub(super) fn rejected_moves<E>(
    g: &FittedGeometry,
    height: usize,
    units: f64,
    mut positions: impl FnMut(Option<usize>, Curve) -> Result<(Curve, Option<Curve>), E>,
    mut checkpoint: impl FnMut() -> Result<(), E>,
) -> Result<Vec<bool>, E> {
    let mut edges = Vec::new();
    let mut rows = vec![Vec::new(); height];
    let mut add = |old: Curve, new: Option<(usize, Curve)>| {
        let mut bounds = old.fast_bounding_box();
        if let Some((_, c)) = &new {
            // Not Box2D::union, which drops a straight axis-aligned curve's
            // zero-area box and with it the rows that curve occupies.
            bounds = hull(bounds, c.fast_bounding_box());
        }
        let first_row = ((bounds.min.y / units).floor() as usize).min(height - 1);
        let last_row = ((bounds.max.y / units).floor() as usize).min(height - 1);
        for row in &mut rows[first_row..=last_row] {
            row.push(edges.len());
        }
        edges.push(Edge {
            old,
            new,
            bounds,
            first_row,
        });
    };
    let mut rejected = vec![false; g.cubics.len()];
    for (i, curve) in g.cubics.iter().enumerate() {
        let (old, proposal) = positions(Some(i), cubic(&curve.points))?;
        let new = proposal.filter(|&c| c != old).map(|c| (i, c));
        if let Some((_, c)) = &new {
            rejected[i] = loops(c, &old);
        }
        add(old, new);
    }
    let mut lines = HashSet::new();
    for region in &g.regions {
        for edge in &region.edges {
            if edge[1] != 0 {
                continue;
            }
            let (a, b) = (edge[3] as usize, edge[4] as usize);
            if !lines.insert((a.min(b), a.max(b))) {
                continue;
            }
            let (a, b) = (&g.nodes[a], &g.nodes[b]);
            let from = point(a.x, a.y);
            let to = point(b.x, b.y);
            add(
                positions(None, Curve {
                    from,
                    ctrl1: from,
                    ctrl2: to,
                    to,
                })?.0,
                None,
            );
        }
    }
    for (y, row) in rows.iter_mut().enumerate() {
        checkpoint()?;
        if row.iter().all(|&i| edges[i].new.is_none()) {
            continue;
        }
        row.sort_unstable_by(|&a, &b| edges[a].bounds.min.x.total_cmp(&edges[b].bounds.min.x));
        for (i, &a) in row.iter().enumerate() {
            let a = &edges[a];
            for &b in &row[i + 1..] {
                let b = &edges[b];
                if b.bounds.min.x > a.bounds.max.x {
                    break;
                }
                if y != a.first_row.max(b.first_row)
                    || a.bounds.max.y < b.bounds.min.y
                    || b.bounds.max.y < a.bounds.min.y
                {
                    continue;
                }
                if let Some((j, c)) = &a.new
                    && intersects(c, &b.old)
                {
                    rejected[*j] = true;
                }
                if let Some((j, c)) = &b.new
                    && intersects(c, &a.old)
                {
                    rejected[*j] = true;
                }
                if let (Some((j, c)), Some((k, d))) = (&a.new, &b.new)
                    && intersects(c, d)
                {
                    rejected[*j] = true;
                    rejected[*k] = true;
                }
            }
        }
    }
    Ok(rejected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contour_fitting::Cubic;

    #[test]
    fn hull_keeps_zero_area_boxes() {
        let edge = |a: [f64; 2], b: [f64; 2]| Box2D::from_points([point(a[0], a[1]), point(b[0], b[1])]);
        // The four sides of a 1600 by 58 rectangle, each a zero-area box.
        let sides = [edge([0., 0.], [1600., 0.]), edge([1600., 0.], [1600., 58.]),
            edge([1600., 58.], [0., 58.]), edge([0., 58.], [0., 0.])];
        assert_eq!(sides.into_iter().reduce(hull), Some(edge([0., 0.], [1600., 58.])));
    }

    #[test]
    fn shared_line_endpoint_is_not_an_interior_crossing() {
        let line = cubic(&[0., 0., 0., 0., 3., 0., 3., 0.]);
        let mut arc = cubic(&[0., 0., 1., 1., 2., 1., 3., 1.]);
        assert!(!intersects(&line, &arc.flip()));
        arc.to.y = -1.;
        assert!(intersects(&line.flip(), &arc));
    }

    #[test]
    fn rejects_a_second_departure_from_a_vertex_in_one_ring() {
        let square = vec![
            [0, 0, 16, 0, 16, 0],
            [16, 0, 16, 16, 16, 16],
            [16, 16, 0, 16, 0, 16],
            [0, 16, 0, 0, 0, 0],
        ];
        let lobe = [0, -1, -1, 0, 0, 0];
        // A shared endpoint of separate rings is allowed.
        assert!(crossing_arcs(&[square.clone(), vec![lobe]]).is_empty());
        let mut folded = square;
        folded.push(lobe);
        assert_eq!(crossing_arcs(&[folded]), vec![(0, 0), (0, 4)]);
    }

    #[test]
    fn subdivision_keeps_a_crossing_at_the_new_endpoint() {
        // The curve meets the vertical segment again at (0, -1.5).
        // Splitting it in half puts that intersection on both new ends.
        let arc = cubic(&[0., 0., 1., 0., 0., -3., -3., -3.]);
        let line = cubic(&[0., 0., 0., 0., 0., -2., 0., -2.]);
        assert!(intersects(&arc, &line));
        assert!(intersects(&line.flip(), &arc.flip()));
    }

    #[test]
    fn rounding_must_not_move_a_curve_across_another_edge() {
        // Two edges in Tenniel's tenth Alice illustration. The unrounded
        // curve misses the line's endpoint; the saved curve crosses it.
        let old = [
            113.50818831,
            252.47876716,
            114.73,
            251.30,
            116.59,
            250.38,
            116.89069929,
            248.55741513,
        ];
        let proposal = [
            old[0],
            old[1],
            114.53346864,
            251.08224811,
            116.51221289,
            250.24482064,
            old[6],
            old[7],
        ];
        let (a, b) = ([115.0104527, 250.99600036], [114.84924891, 250.07948606]);
        let line = [a[0], a[1], a[0], a[1], b[0], b[1], b[0], b[1]];
        let mut g = FittedGeometry {
            layers: None,
            cubic_storage_slots: 2,
            nodes: vec![],
            regions: vec![],
            cubics: vec![
                Cubic {
                    index: 0,
                    points: proposal,
                },
                Cubic {
                    index: 1,
                    points: line,
                },
            ],
        };
        check_positions(&mut g, &[old, line], 287, 1., &AtomicBool::new(false), Some).unwrap();
        assert_eq!(g.cubics[0].points, proposal);
        retain_disjoint(&mut g, &[old, line], 287, &AtomicBool::new(false));
        assert_eq!(g.cubics[0].points, old);
    }
}
