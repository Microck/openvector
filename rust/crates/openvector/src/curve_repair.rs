//! Separate crossed boundaries by adjusting handles at fixed signed area.
//! When the knots themselves have crossed, refit the same intervals using the
//! original sample positions. Both operations retain the region partition.
use super::{Curve, cubic, loops};
use crate::contour_fitting::FittedEdge;
use crate::{contour_fitting::FittedGeometry, decimal_format::stream_hundredths};
use lyon_geom::{Box2D, point};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::atomic::{AtomicBool, Ordering},
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn band_pairs_match_original_sweep() {
        let mut boxes = Vec::new();
        for x in [-200., -100., -0.5, 0., 0.5, 100., 200.] {
            for y in [-200., -100., -0.5, 0., 0.5, 100., 200.] {
                for (w, h) in [(0., 0.), (100., 0.), (0., 100.), (200., 200.)] {
                    boxes.push(Box2D::new(point(x, y), point(x + w, y + h)));
                }
            }
        }
        let mut seed = 7_u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 32) as u32
        };
        for _ in 0..1000 {
            let x = f64::from(next() % 4000) / 2. - 1000.;
            let y = f64::from(next() % 4000) / 2. - 1000.;
            let w = f64::from(next() % 401);
            let h = f64::from(next() % 401);
            boxes.push(Box2D::new(point(x, y), point(x + w, y + h)));
        }
        let short_count = boxes.len();
        boxes.push(Box2D::new(point(-0.5, -1.0e12), point(0.5, 1.0e12)));
        for bounds in [&boxes[..0], &boxes[..1], &boxes[..196], &boxes[..short_count], boxes.as_slice()] {
            let edges: Vec<_> = bounds.iter().map(|&bounds| {
                let native = cubic(&[0.; 8]);
                Edge { native, grid: native, bounds, slot: None }
            }).collect();
            let order = edge_sweep_order(&edges);
            let mut expected = Vec::new();
            for (at, &i) in order.iter().enumerate() {
                for &j in &order[at + 1..] {
                    if edges[j].bounds.min.x > edges[i].bounds.max.x {
                        break;
                    }
                    if overlap(edges[i].bounds, edges[j].bounds) {
                        expected.push((i, j));
                    }
                }
            }
            let mut actual = Vec::new();
            overlapping_pairs(&edges, &order, None, &AtomicBool::new(false), |i, j| actual.push((i, j))).unwrap();
            for step in [2, 13, edges.len() + 1] {
                let pending: Vec<_> = (0..edges.len()).map(|i| (i + 1) % step == 0).collect();
                let mut selected = Vec::new();
                overlapping_pairs(&edges, &order, Some(&pending), &AtomicBool::new(false), |i, j| {
                    selected.push((i, j));
                }).unwrap();
                let filtered: Vec<_> = actual.iter().copied()
                    .filter(|&(i, j)| pending[i] || pending[j])
                    .collect();
                assert_eq!(selected, filtered);
            }
            let mut ranks = vec![0; edges.len()];
            for (rank, &i) in order.iter().enumerate() {
                ranks[i] = rank;
            }
            actual.sort_unstable_by_key(|&(i, j)| (ranks[i], ranks[j]));
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn repair_index_matches_both_coordinate_systems_after_a_move() {
        let line = |x: f64, y: f64| {
            Edge::new(cubic(&[x, y, x, y, x, y + 1., x, y + 1.]), None).unwrap()
        };
        let mut edges = [
            line(10., 3.),
            line(-5., 4.),
            line(0., 0.),
            line(1000., 1000.),
            line(10.004, 4.004),
        ];
        let order = edge_sweep_order(&edges);
        let mut index = RepairIndex::new(&edges, &order);
        assert!(!index.any(&line(20., 6.), |_| true));
        let rank = order.iter().position(|&i| i == 0).unwrap();
        for x in [10., -5., 1000.] {
            edges[0] = line(x, 3.);
            index.replace(rank, &edges[0]);
            for query in edges.into_iter().chain([line(x, 4.), line(x, 2.)]) {
                for (i, edge) in edges.iter().enumerate() {
                    let overlaps = overlap(query.bounds, edge.bounds)
                        || overlap(query.native.fast_bounding_box(), edge.native.fast_bounding_box());
                    let found = index.any(&query, |j| j == i && overlaps);
                    assert_eq!(found, overlaps);
                }
            }
        }
    }

    #[test]
    fn area_is_invariant_before_export_rounding() {
        let a = cubic(&[
            21795., 23647., 21607., 23609., 21927., 24289., 22183., 23619.,
        ]);
        let chord = a.to - a.from;
        let mut q = a;
        q.ctrl2.x += chord.length();
        let moved = preserve_area(a, q);
        assert_eq!((a.from, a.to), (moved.from, moved.to));
        assert!((area(a) - area(moved)).abs() < 1e-6);
    }
    #[test]
    fn repair_retains_shared_endpoint_and_removes_interior_intersection() {
        use crate::contour_fitting::Cubic;
        let points = [
            [
                206.32, 222.31, 206.68, 219.65, 207.17, 217.04, 207.57, 214.39,
            ],
            [
                206.07, 224.20, 210.78, 224.16, 205.67, 216.11, 207.57, 214.39,
            ],
        ];
        let mut g = FittedGeometry {
            layers: None,
            cubic_storage_slots: 2,
            cubics: points
                .iter()
                .enumerate()
                .map(|(index, p)| Cubic { index, points: *p })
                .collect(),
            nodes: vec![],
            regions: vec![],
        };
        assert!(transverse(cubic(&points[0]), cubic(&points[1])));
        repair(&mut g, &AtomicBool::new(false)).unwrap();
        let (a, b) = (cubic(&g.cubics[0].points), cubic(&g.cubics[1].points));
        assert!(separate(a, b));
        assert_eq!(a.to, b.to);
        for (curve, original) in [a, b].into_iter().zip(points) {
            assert_eq!(curve.from, cubic(&original).from);
            assert_eq!(curve.to, cubic(&original).to);
        }
    }

    fn crossed_lines() -> FittedGeometry {
        use crate::{contour_fitting::FitRegion, fitting::FitNode};
        let points = [(0., 0.), (2., 2.), (0., 2.), (2., 0.)];
        let nodes = points.map(|(x, y)| FitNode {
            x,
            y,
            kind: 0,
            cubic: -1,
        });
        let region = |a: usize, b: usize| FitRegion {
            bgra: [0; 4],
            pixel_count: 1,
            color_index: 0,
            parent: -1,
            contour: vec![a, b],
            boundary: vec![],
            edges: vec![[0, 0, -1, a as i64, b as i64, 0, 1]],
        };
        FittedGeometry {
            layers: None,
            cubic_storage_slots: 0,
            cubics: vec![],
            nodes: nodes.into(),
            regions: vec![region(0, 1), region(2, 3)],
        }
    }

    #[test]
    fn a_rejected_movement_preserves_the_independent_span() {
        let mut trial = crossed_lines();
        let mut extra = trial.regions[0].clone();
        extra.contour = vec![4, 5];
        extra.edges[0][3..5].copy_from_slice(&[4, 5]);
        trial.regions.push(extra);
        for x in [4., 6.] {
            let mut n = trial.nodes[0].clone();
            n.x = x;
            n.y = 5.;
            trial.nodes.push(n);
        }
        let mut base = trial.clone();
        base.nodes[1].y = 0.;
        base.nodes[3].y = 2.;
        trial.nodes[4].y = 4.;
        restrict_coordinates(&base, &mut trial, &AtomicBool::new(false)).unwrap();
        assert_eq!(
            [trial.nodes[1].y, trial.nodes[3].y, trial.nodes[4].y],
            [0., 2., 4.]
        );
    }

    #[test]
    fn crossing_correction_retains_a_smaller_valid_move() {
        let mut trial = crossed_lines();
        let mut base = trial.clone();
        base.nodes[1].y = 0.;
        base.nodes[3].y = 2.;
        damp_coordinates(&base, &mut trial, 0.005, &AtomicBool::new(false)).unwrap();
        assert_eq!([trial.nodes[1].y, trial.nodes[3].y], [1., 1.]);
        let (edges, _) = collect_edges(&trial).unwrap();
        assert!(separate(edges[0].native, edges[1].native));
        assert!(separate(edges[0].grid, edges[1].grid));
    }

    #[test]
    fn projection_refreshes_a_cubic_that_shares_a_retracted_line_knot() {
        use crate::contour_fitting::Cubic;
        let mut trial = crossed_lines();
        trial.regions[0].edges[0][3..5].copy_from_slice(&[1, 0]);
        let mut last = trial.nodes[0].clone();
        last.x = 4.;
        last.y = -0.;
        trial.nodes.push(last);
        trial.cubic_storage_slots = 1;
        trial.cubics.push(Cubic { index: 0, points: [2., 2., 2.5, 0., 3.5, 0., 4., -0.] });

        let mut region = trial.regions[0].clone();
        region.contour = vec![1, 4];
        region.edges = vec![[0, 1, -1, 1, 4, 0, 1]];
        trial.regions.push(region);

        let mut baseline = trial.clone();
        baseline.nodes[1].y = 0.;
        baseline.nodes[3].y = 2.;
        baseline.cubics[0].points[1] = 0.;
        for (min_move, expected) in [(None, 0.), (Some(0.005), 1.)] {
            let mut projected = trial.clone();
            project_coordinates(&baseline, &mut projected, min_move, &AtomicBool::new(false)).unwrap();
            assert_eq!(projected.nodes[1].y, expected);
            assert_eq!(projected.cubics[0].points[1], expected);
        }
    }

    #[test]
    fn intersecting_straight_spans_recover_their_source_knots() {
        let mut geometry = crossed_lines();
        let reference = [0., 0., 2., 0., 0., 2., 2., 2.];
        repair_crossings(&mut geometry, &reference, &AtomicBool::new(false)).unwrap();
        for (i, node) in geometry.nodes.iter().enumerate() {
            assert_eq!(
                [node.x, node.y],
                [f64::from(reference[2 * i]), f64::from(reference[2 * i + 1])]
            );
        }
        assert!(geometry.cubics.is_empty());
        assert!(geometry.regions.iter().all(|r| r.edges.len() == 1));
    }

    #[test]
    fn refit_retains_a_right_angle_at_a_shared_knot() {
        use crate::fitting::FitNode;
        let mut geometry = crossed_lines();
        geometry.nodes.push(FitNode {
            x: 0.,
            y: -1.,
            kind: 0,
            cubic: -1,
        });
        let mut third = geometry.regions[0].clone();
        third.contour = vec![0, 4];
        third.edges[0][3..5].copy_from_slice(&[0, 4]);
        geometry.regions.push(third);
        repair_crossings(
            &mut geometry,
            &[0., 0., 2., 0., 0., 2., 2., 2., 0., -1.],
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(geometry.nodes[1].y, 0.);
    }

    #[test]
    fn refit_rejects_new_contact_with_a_third_line() {
        use crate::fitting::FitNode;
        let mut geometry = crossed_lines();
        geometry
            .nodes
            .extend([(1., 0.), (1., -1.)].map(|(x, y)| FitNode {
                x,
                y,
                kind: 0,
                cubic: -1,
            }));
        let mut third = geometry.regions[0].clone();
        third.contour = vec![4, 5];
        third.edges[0][3..5].copy_from_slice(&[4, 5]);
        geometry.regions.push(third);
        let original = geometry.clone();
        repair_crossings(
            &mut geometry,
            &[0., 0., 2., 0., 0., 2., 2., 2., 1., 0., 1., -1.],
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(geometry, original);
    }
}

fn controls(c: Curve) -> [lyon_geom::Point<f64>; 4] {
    [c.from, c.ctrl1, c.ctrl2, c.to]
}

fn area(c: Curve) -> f64 {
    let b = c.ctrl1 - c.from;
    let e = c.ctrl2 - c.from;
    let z = c.to - c.from;
    3. * b.cross(e) + 3. * b.cross(z) + 6. * e.cross(z)
}

fn preserve_area(c: Curve, mut q: Curve) -> Curve {
    // Translating both handles makes signed area affine in the translation.
    let v = (q.ctrl2 - q.ctrl1) * 3. + (q.to - q.from) * 9.;
    let gradient = lyon_geom::vector(v.y, -v.x);
    if gradient.square_length() > 0. {
        let correction = gradient * ((area(c) - area(q)) / gradient.square_length());
        q.ctrl1 += correction;
        q.ctrl2 += correction;
    } else if area(c) != area(q) {
        return c;
    }
    q
}

fn transverse(a: Curve, b: Curve) -> bool {
    let inside = |t: f64| t > 0. && t < 1.;
    let hit = |t, u| {
        let (x, y) = (a.derivative(t), b.derivative(u));
        inside(t) && inside(u) && x.cross(y) != 0.
    };
    match (a.is_linear(0.), b.is_linear(0.)) {
        (true, true) => a
            .baseline()
            .intersection_t(&b.baseline())
            .is_some_and(|(t, u)| hit(t, u)),
        (true, false) => b
            .line_segment_intersections_t(&a.baseline())
            .iter()
            .any(|&(u, t)| hit(t, u)),
        (false, true) => a
            .line_segment_intersections_t(&b.baseline())
            .iter()
            .any(|&(t, u)| hit(t, u)),
        _ => a.cubic_intersections_t(&b).iter().any(|&(t, u)| hit(t, u)),
    }
}

fn separate(a: Curve, b: Curve) -> bool {
    let allowed = [a.from, a.to].map(|p| [b.from, b.to].contains(&p).then_some(p));
    separated_pieces(a, b, &allowed, 0)
}

fn separated_pieces(
    a: Curve,
    b: Curve,
    allowed: &[Option<lyon_geom::Point<f64>>; 2],
    depth: u32,
) -> bool {
    let pa = controls(a);
    let pb = controls(b);
    let endpoints_ok = || {
        [a.from, a.to]
            .into_iter()
            .all(|p| ![b.from, b.to].contains(&p) || allowed.contains(&Some(p)))
    };
    let axis = |n: lyon_geom::Vector<f64>| {
        let range = |c: [lyon_geom::Point<f64>; 4]| {
            c.into_iter()
                .map(|p| (p - a.from).dot(n))
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
                    (lo.min(v), hi.max(v))
                })
        };
        let (al, ah) = range(pa);
        let (bl, bh) = range(pb);
        ah < bl || bh < al || (al < ah && bl < bh && (ah == bl || bh == al) && endpoints_ok())
    };
    if axis(lyon_geom::vector(1., 0.)) || axis(lyon_geom::vector(0., 1.)) {
        return true;
    }
    for p in [pa, pb] {
        for i in 0..3 {
            for j in i + 1..4 {
                let v = p[j] - p[i];
                if axis(lyon_geom::vector(-v.y, v.x)) {
                    return true;
                }
            }
        }
    }
    // Unresolved contact is ineligible. Beyond this depth a centipixel
    // export has far less resolution than the subdivisions being tested.
    if depth >= 36 {
        return false;
    }
    let size = |c: Curve| {
        let b = c.fast_bounding_box();
        b.width().max(b.height())
    };
    if size(a) >= size(b) {
        let (l, r) = a.split(0.5);
        separated_pieces(l, b, allowed, depth + 1) && separated_pieces(r, b, allowed, depth + 1)
    } else {
        let (l, r) = b.split(0.5);
        separated_pieces(a, l, allowed, depth + 1) && separated_pieces(a, r, allowed, depth + 1)
    }
}

#[derive(Clone, Copy)]
struct Edge {
    native: Curve,
    grid: Curve,
    bounds: Box2D<f64>,
    slot: Option<usize>,
}

impl Edge {
    fn new(native: Curve, slot: Option<usize>) -> Option<Self> {
        let mut grid = native;
        for p in [
            &mut grid.from,
            &mut grid.ctrl1,
            &mut grid.ctrl2,
            &mut grid.to,
        ] {
            p.x = stream_hundredths(p.x)? as f64;
            p.y = stream_hundredths(p.y)? as f64;
        }
        Some(Self {
            native,
            grid,
            bounds: grid.fast_bounding_box(),
            slot,
        })
    }

    fn proposal(self, target: Curve, t: f64) -> Self {
        let mut q = self.grid;
        q.ctrl1 += (target.ctrl1 - q.ctrl1) * t;
        q.ctrl2 += (target.ctrl2 - q.ctrl2) * t;
        let mut grid = preserve_area(self.grid, q);
        for p in [&mut grid.ctrl1, &mut grid.ctrl2] {
            p.x = p.x.round();
            p.y = p.y.round()
        }
        let mut native = self.native;
        native.ctrl1 = grid.ctrl1 / 100.;
        native.ctrl2 = grid.ctrl2 / 100.;
        Self {
            native,
            grid,
            bounds: grid.fast_bounding_box(),
            ..self
        }
    }
}

fn overlap(a: Box2D<f64>, b: Box2D<f64>) -> bool {
    a.min.x <= b.max.x && b.min.x <= a.max.x && a.min.y <= b.max.y && b.min.y <= a.max.y
}

/// A box tree over the sweep order. Repairs can move an edge past its
/// neighbors, so update its ancestors and keep the original leaf order.
struct RepairIndex<'a> {
    order: &'a [usize],
    boxes: Vec<Box2D<f64>>,
}

impl<'a> RepairIndex<'a> {
    fn bounds(edge: &Edge) -> Box2D<f64> {
        // Both boxes must use pixels. Include zero-area boxes for straight
        // spans and keep the exact grid and native tests at the leaves.
        let grid = Box2D::new(edge.bounds.min / 100., edge.bounds.max / 100.);
        super::hull(grid, edge.native.fast_bounding_box())
    }

    fn new(edges: &[Edge], order: &'a [usize]) -> Self {
        // Leaves start at n. Internal nodes 1..n have children 2i and 2i+1.
        let mut boxes = Vec::with_capacity(2 * order.len());
        boxes.resize(order.len(), Box2D::zero());
        boxes.extend(order.iter().map(|&i| Self::bounds(&edges[i])));
        for i in (1..order.len()).rev() {
            boxes[i] = super::hull(boxes[2 * i], boxes[2 * i + 1]);
        }
        Self { order, boxes }
    }

    fn replace(&mut self, rank: usize, edge: &Edge) {
        let mut i = self.order.len() + rank;
        self.boxes[i] = Self::bounds(edge);
        while i > 1 {
            i /= 2;
            self.boxes[i] = super::hull(self.boxes[2 * i], self.boxes[2 * i + 1]);
        }
    }

    fn any(&self, edge: &Edge, test: impl Fn(usize) -> bool) -> bool {
        self.visit(1, Self::bounds(edge), &test)
    }

    fn visit(&self, i: usize, bounds: Box2D<f64>, test: &impl Fn(usize) -> bool) -> bool {
        if !overlap(bounds, self.boxes[i]) {
            return false;
        }
        if i >= self.order.len() {
            return test(self.order[i - self.order.len()]);
        }
        self.visit(2 * i, bounds, test) || self.visit(2 * i + 1, bounds, test)
    }
}

fn search(
    i: usize,
    j: usize,
    edges: &[Edge],
    index: &RepairIndex<'_>,
    target: Curve,
    radius: f64,
    limit: f64,
) -> Option<(Edge, f64)> {
    let old = edges[i];
    let neighbor = edges[j];
    let separated =
        |e: Edge| separate(e.grid, neighbor.grid) && separate(e.native, neighbor.native);
    let test = |s| old.proposal(target, s);
    let mut lo = 0.;
    let mut hi = radius.min(1.);
    let mut new = loop {
        let e = test(hi);
        if separated(e) {
            break e;
        }
        if hi == radius {
            return None;
        }
        lo = hi;
        hi = (hi * 2.).min(radius);
    };
    for _ in 0..16 {
        let mid = (lo + hi) / 2.;
        let e = test(mid);
        if separated(e) {
            new = e;
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let cost = (new.grid.ctrl1 - old.grid.ctrl1).square_length()
        + (new.grid.ctrl2 - old.grid.ctrl2).square_length();
    if cost >= limit || loops(&new.grid, &old.grid) || loops(&new.native, &old.native) {
        return None;
    }
    let native_bounds = new.native.fast_bounding_box();
    if index.any(&new, |n| {
        let e = &edges[n];
        n != i
            && n != j
            && ((overlap(new.bounds, e.bounds)
                && !separate(new.grid, e.grid)
                && separate(old.grid, e.grid))
                || (overlap(native_bounds, e.native.fast_bounding_box())
                    && !separate(new.native, e.native)
                    && separate(old.native, e.native)))
    }) {
        return None;
    }
    Some((new, cost))
}

fn axis_candidate(
    i: usize,
    j: usize,
    edges: &[Edge],
    index: &RepairIndex<'_>,
    mut limit: f64,
) -> Option<(Edge, f64)> {
    let old = edges[i];
    old.slot?;
    let radius = (old.bounds.max - old.bounds.min).length();
    let mut best = None;
    for k in 0..4 {
        for sign in [-1., 1.] {
            let mut q = old.grid;
            match k {
                0 => q.ctrl1.x += sign,
                1 => q.ctrl1.y += sign,
                2 => q.ctrl2.x += sign,
                _ => q.ctrl2.y += sign,
            }
            if let Some(proposal) = search(i, j, edges, index, q, radius, limit) {
                limit = proposal.1;
                best = Some(proposal);
            }
        }
    }
    best
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Span {
    Cubic(usize),
    Line(usize, usize),
}

impl Span {
    fn from_edge(e: &FittedEdge) -> Self {
        if e[1] != 0 {
            return Self::Cubic(e[0] as usize);
        }
        let (a, b) = (e[3] as usize, e[4] as usize);
        Self::line(a, b)
    }

    fn line(a: usize, b: usize) -> Self {
        Self::Line(a.min(b), a.max(b))
    }
}

fn source_targets(
    g: &FittedGeometry,
    edges: &[Edge],
    pairs: &[(usize, usize)],
) -> HashMap<usize, Curve> {
    let mut needed: HashMap<_, _> = pairs
        .iter()
        .flat_map(|&(i, j)| [i, j])
        .filter_map(|i| edges[i].slot.map(|slot| (g.cubics[slot].index, i)))
        .collect();
    let mut targets = HashMap::new();
    for r in &g.regions {
        for e in &r.edges {
            if e[1] == 0 {
                continue;
            }
            let Some(i) = needed.remove(&(e[0] as usize)) else {
                continue;
            };
            let mut q = edges[i].grid;
            let n = r.contour.len();
            let a = e[5] as usize;
            let mut b = e[6] as usize;
            if b <= a {
                b += n;
            }
            let at = |k: usize| {
                let v = &g.nodes[r.contour[k % n]];
                point(v.x * 100., v.y * 100.)
            };
            let project = |p: lyon_geom::Point<f64>| {
                let mut best = p;
                let mut distance = f64::INFINITY;
                for k in a..b {
                    let start = at(k);
                    let direction = at(k + 1) - start;
                    let location = if direction.square_length() == 0. {
                        start
                    } else {
                        start
                            + direction
                                * ((p - start).dot(direction) / direction.square_length())
                                    .clamp(0., 1.)
                    };
                    let d = (p - location).square_length();
                    if d < distance {
                        best = location;
                        distance = d;
                    }
                }
                point(best.x.round(), best.y.round())
            };
            q.ctrl1 = project(q.ctrl1);
            q.ctrl2 = project(q.ctrl2);
            targets.insert(i, q);
        }
    }
    targets
}

fn line_edge(g: &FittedGeometry, [start, end]: [usize; 2]) -> Option<Edge> {
    let (a, b) = (&g.nodes[start], &g.nodes[end]);
    let (a, b) = (point(a.x, a.y), point(b.x, b.y));
    Edge::new(Curve { from: a, ctrl1: a, ctrl2: b, to: b }, None)
}

fn collect_edges(g: &FittedGeometry) -> Option<(Vec<Edge>, Vec<[usize; 2]>)> {
    let mut edges = g
        .cubics
        .iter()
        .enumerate()
        .map(|(i, c)| Edge::new(cubic(&c.points), Some(i)))
        .collect::<Option<Vec<_>>>()?;
    let mut lines = Vec::new();
    let mut seen = HashSet::new();
    for r in &g.regions {
        for e in &r.edges {
            if e[1] != 0 {
                continue;
            }
            let (i, j) = (e[3] as usize, e[4] as usize);
            let span = Span::from_edge(e);
            if !seen.insert(span) {
                continue;
            }
            lines.push([i, j]);
            edges.push(line_edge(g, [i, j])?);
        }
    }
    Some((edges, lines))
}

fn sweep_cmp(edges: &[Edge], a: usize, b: usize) -> std::cmp::Ordering {
    edges[a]
        .bounds
        .min
        .x
        .total_cmp(&edges[b].bounds.min.x)
        .then(a.cmp(&b))
}

fn edge_sweep_order(edges: &[Edge]) -> Vec<usize> {
    let mut order: Vec<_> = (0..edges.len()).collect();
    order.sort_unstable_by(|&a, &b| sweep_cmp(edges, a, b));
    order
}

fn update_sweep_order(edges: &[Edge], order: &mut Vec<usize>, changed: &[bool]) {
    let mut moved = Vec::new();
    order.retain(|&i| {
        if changed[i] {
            moved.push(i);
        }
        !changed[i]
    });
    moved.sort_unstable_by(|&a, &b| sweep_cmp(edges, a, b));

    // The retained prefix is still sorted. Merge from the back so unread
    // entries stay in place, including the prefix before the first move.
    let mut kept = order.len();
    order.resize(edges.len(), 0);
    while let Some(&j) = moved.last() {
        let dest = kept + moved.len() - 1;
        if kept > 0 && sweep_cmp(edges, order[kept - 1], j).is_gt() {
            kept -= 1;
            order[dest] = order[kept];
        } else {
            order[dest] = j;
            moved.pop();
        }
    }
}

fn overlapping_pairs(
    edges: &[Edge],
    order: &[usize],
    pending: Option<&[bool]>,
    cancel: &AtomicBool,
    mut visit: impl FnMut(usize, usize),
) -> Option<()> {
    // At least one pixel wide; the mean height bounds total memberships to
    // roughly three per edge even when a few edges span very tall images.
    let band_width = edges.iter()
        .map(|e| e.bounds.height() / edges.len() as f64)
        .sum::<f64>()
        .max(100.);
    let first_bands: Vec<_> = edges.iter().map(|e| (e.bounds.min.y / band_width).floor() as i64).collect();
    let mut bands = BTreeMap::<i64, Vec<usize>>::new();
    for &i in order {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        // Include both ends so contacts on a band boundary also meet
        // degenerate boxes in the adjacent band.
        let last = (edges[i].bounds.max.y / band_width).floor() as i64;
        for band in first_bands[i]..=last {
            bands.entry(band).or_default().push(i);
        }
    }
    let mut pending_row = Vec::new();
    for (band, row) in bands {
        pending_row.clear();
        if let Some(pending) = pending {
            pending_row.extend(row.iter().copied().filter(|&i| pending[i]));
        }
        let mut pending_after = 0;
        for (at, &i) in row.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let following = match pending {
                Some(pending) if pending[i] => {
                    pending_after += 1;
                    &row[at + 1..]
                }
                Some(_) => &pending_row[pending_after..],
                None => &row[at + 1..],
            };
            for &j in following {
                if edges[j].bounds.min.x > edges[i].bounds.max.x {
                    break;
                }
                // A pair spanning several bands is visited only in its first
                // shared band. Each row retains the original x-sweep order.
                if band == first_bands[i].max(first_bands[j])
                    && overlap(edges[i].bounds, edges[j].bounds)
                {
                    visit(i, j);
                }
            }
        }
    }
    Some(())
}

fn repair(g: &mut FittedGeometry, cancel: &AtomicBool) -> Option<HashSet<Span>> {
    let (mut edges, lines) = collect_edges(g)?;
    let order = edge_sweep_order(&edges);
    let mut pairs = Vec::new();
    overlapping_pairs(&edges, &order, None, cancel, |i, j| {
        let a = edges[i];
        let b = edges[j];
        if transverse(a.grid, b.grid) && !separate(a.grid, b.grid) {
            pairs.push((i, j))
        }
    })?;
    if pairs.is_empty() {
        return Some(HashSet::new());
    }
    let mut ranks = vec![0; edges.len()];
    for (rank, &i) in order.iter().enumerate() {
        ranks[i] = rank;
    }
    // Repair mutates edges, so restore the exact original pair sequence.
    pairs.sort_unstable_by_key(|&(i, j)| (ranks[i], ranks[j]));
    let targets = source_targets(g, &edges, &pairs);
    let mut index = RepairIndex::new(&edges, &order);
    let mut failed = Vec::new();
    for (i, j) in pairs {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        if separate(edges[i].grid, edges[j].grid) {
            continue;
        }
        let choose = |left: Option<(Edge, f64)>, right: Option<(Edge, f64)>| match (left, right) {
            (Some(l), Some(r)) if r.1 < l.1 => Some((j, r.0)),
            (Some(l), _) => Some((i, l.0)),
            (_, Some(r)) => Some((j, r.0)),
            _ => None,
        };
        let directed = |i, j| {
            targets
                .get(&i)
                .and_then(|&q| search(i, j, &edges, &index, q, 1., f64::INFINITY))
        };
        let selected = choose(directed(i, j), directed(j, i)).or_else(|| {
            let left = axis_candidate(i, j, &edges, &index, f64::INFINITY);
            let limit = left.map_or(f64::INFINITY, |v| v.1);
            let right = axis_candidate(j, i, &edges, &index, limit);
            choose(left, right)
        });
        if let Some((id, e)) = selected {
            let pts = &mut g.cubics[e.slot.unwrap()].points;
            pts[2..6].copy_from_slice(&[
                e.native.ctrl1.x,
                e.native.ctrl1.y,
                e.native.ctrl2.x,
                e.native.ctrl2.y,
            ]);
            index.replace(ranks[id], &e);
            edges[id] = e
        } else {
            failed.push((i, j));
        }
    }
    let key = |i: usize| match edges[i].slot {
        Some(s) => Span::Cubic(g.cubics[s].index),
        None => {
            let [a, b] = lines[i - g.cubics.len()];
            Span::line(a, b)
        }
    };
    Some(
        failed
            .into_iter()
            .filter(|&(i, j)| !separate(edges[i].grid, edges[j].grid))
            .flat_map(|(i, j)| [key(i), key(j)])
            .collect(),
    )
}

// A refit can move a knot, so the old and new contact points may differ.
fn refit_disjoint(
    original: &FittedGeometry,
    trial: &FittedGeometry,
    cancel: &AtomicBool,
) -> Option<bool> {
    let (before, _) = collect_edges(original)?;
    let (after, _) = collect_edges(trial)?;
    let order = edge_sweep_order(&after);
    let index = RepairIndex::new(&after, &order);
    let separated = |a: Curve, b: Curve, old_a: Curve, old_b: Curve, lines: bool| {
        if !overlap(a.fast_bounding_box(), b.fast_bounding_box()) {
            return true;
        }
        let allowed = [(a.from, old_a.from), (a.to, old_a.to)].map(|(p, old)| {
            [(b.from, old_b.from), (b.to, old_b.to)]
                .contains(&(p, old))
                .then_some(p)
        });
        // Orthogonal lines have zero-width axis projections. Their rays
        // intersect only at the allowed knot unless they overlap collinearly.
        if lines && let Some(knot) = allowed.into_iter().flatten().next() {
            let ray = |c: Curve| {
                if c.from == knot {
                    c.to - knot
                } else {
                    c.from - knot
                }
            };
            let (u, v) = (ray(a), ray(b));
            return u.cross(v) != 0. || u.dot(v) < 0.;
        }
        separated_pieces(a, b, &allowed, 0)
    };
    for (i, (&a, &old)) in after.iter().zip(&before).enumerate() {
        if a.native == old.native {
            continue;
        }
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        if a.slot.is_some() && (loops(&a.native, &old.native) || loops(&a.grid, &old.grid)) {
            return Some(false);
        }
        if index.any(&a, |j| {
            let (b, prev) = (after[j], before[j]);
            let lines = a.slot.is_none() && b.slot.is_none();
            i != j
                && (!separated(a.native, b.native, old.native, prev.native, lines)
                    || !separated(a.grid, b.grid, old.grid, prev.grid, lines))
        }) {
            return Some(false);
        }
    }
    Some(true)
}

pub(crate) fn repair_crossings(
    g: &mut FittedGeometry,
    reference: &[f32],
    cancel: &AtomicBool,
) -> Option<()> {
    let failed = repair(g, cancel)?;
    if failed.is_empty() || reference.is_empty() {
        return Some(());
    }
    // A handle cannot move an intersecting line. Refit the original intervals
    // around the affected shared knots, preserving the number of editable anchors.
    let mut trial = g.clone();
    let mut moved = vec![false; g.nodes.len()];
    for r in &g.regions {
        for e in &r.edges {
            if !failed.contains(&Span::from_edge(e)) {
                continue;
            }
            let n = r.contour.len();
            let a = e[5] as usize;
            let mut b = e[6] as usize;
            if b <= a {
                b += n;
            }
            for k in a..=b {
                let i = r.contour[k % n];
                let v = &mut trial.nodes[i];
                let (x, y) = (f64::from(reference[2 * i]), f64::from(reference[2 * i + 1]));
                moved[i] |= v.x != x || v.y != y;
                v.x = x;
                v.y = y;
            }
        }
    }
    let mut slots = crate::curve_coverage::cubic_slots(g);
    for r in &trial.regions {
        for e in &r.edges {
            if e[1] == 0 {
                continue;
            }
            let Some(slot) = slots[e[0] as usize].take() else {
                continue;
            };
            let n = r.contour.len();
            let a = e[5] as usize;
            let mut b = e[6] as usize;
            if b <= a {
                b += n;
            }
            if !(a..=b).any(|k| moved[r.contour[k % n]]) {
                continue;
            }
            let mut q =
                crate::fitting::interval_curve(&trial.nodes, &r.contour, a as i64, b as i64).curve;
            for (k, idx) in [(0, e[3]), (3, e[4])] {
                let v = &trial.nodes[idx as usize];
                q[k] = [v.x, v.y];
            }
            if e[1] == 2 {
                q.reverse();
            }
            trial.cubics[slot].points.copy_from_slice(q.as_flattened());
        }
    }
    if repair(&mut trial, cancel)?.is_empty() && refit_disjoint(g, &trial, cancel)? {
        *g = trial;
    }
    Some(())
}

// Each coordinate belongs to the shared graph. If a proposed movement makes
// a span loop or two boundaries cross, withdraw the incident coordinates.
pub(crate) fn restrict_coordinates(
    original: &FittedGeometry,
    trial: &mut FittedGeometry,
    cancel: &AtomicBool,
) -> Option<()> {
    project_coordinates(original, trial, None, cancel)
}

/// Resolve invalid spans by testing smaller shared displacements.
pub(crate) fn damp_coordinates(
    original: &FittedGeometry,
    trial: &mut FittedGeometry,
    min_move: f64,
    cancel: &AtomicBool,
) -> Option<()> {
    project_coordinates(original, trial, Some(min_move), cancel)
}

fn projection_rejections(
    baseline: &[Edge],
    edges: &[Edge],
    order: &[usize],
    pending: Option<&[bool]>,
    cancel: &AtomicBool,
) -> Option<Vec<bool>> {
    let mut rejected = vec![false; edges.len()];
    for &i in order {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        if pending.is_some_and(|pending| !pending[i]) {
            continue;
        }
        let a = edges[i];
        let changed = a.native != baseline[i].native;
        if changed
            && a.slot.is_some()
            && (loops(&a.grid, &baseline[i].grid) || loops(&a.native, &baseline[i].native))
        {
            rejected[i] = true;
        }
    }
    overlapping_pairs(edges, order, pending, cancel, |i, j| {
        let a = edges[i];
        let b = edges[j];
        if !(a.native != baseline[i].native || b.native != baseline[j].native) {
            return;
        }
        if (transverse(a.grid, b.grid) && !separate(a.grid, b.grid))
            || (transverse(a.native, b.native) && !separate(a.native, b.native))
        {
            rejected[i] = true;
            rejected[j] = true;
        }
    })?;
    Some(rejected)
}

fn project_coordinates(
    original: &FittedGeometry,
    trial: &mut FittedGeometry,
    min_move: Option<f64>,
    cancel: &AtomicBool,
) -> Option<()> {
    let (baseline, original_lines) = collect_edges(original)?;
    let (mut edges, lines) = collect_edges(trial)?;
    let mut order = edge_sweep_order(&edges);
    let mut endpoints = crate::curve_coverage::cubic_endpoints(original)?;
    endpoints.extend(original_lines.into_iter().map(|[a, b]| [a.min(b), a.max(b)]));
    let mut retracted = vec![false; trial.nodes.len()];
    let mut pending: Option<Vec<bool>> = None;
    let retract = |old: f64, current: f64| {
        let Some(minimum) = min_move else { return old };
        let half = (current - old) * 0.5;
        if half.abs() >= minimum {
            old + half
        } else {
            old
        }
    };
    loop {
        let mut rejected = projection_rejections(&baseline, &edges, &order, pending.as_deref(), cancel)?;
        #[cfg(test)]
        {
            let (full_edges, _) = collect_edges(trial)?;
            assert_eq!(edges.len(), full_edges.len());
            assert_eq!(order, edge_sweep_order(&full_edges));
            for (&a, &b) in edges.iter().zip(&full_edges) {
                let bits = |curve: Curve| controls(curve).map(|p| [p.x.to_bits(), p.y.to_bits()]);
                assert_eq!(bits(a.native), bits(b.native));
                assert_eq!(bits(a.grid), bits(b.grid));
            }
            let full = projection_rejections(&baseline, &full_edges, &order, None, cancel)?;
            assert_eq!(rejected, full);
        }
        if !rejected.iter().any(|r| *r) {
            break;
        }
        retracted.fill(false);
        for (i, _) in rejected.iter().enumerate().filter(|(_, r)| **r) {
            for n in endpoints[i] {
                let already_retracted = std::mem::replace(&mut retracted[n], true);
                if min_move.is_none() || !already_retracted {
                    let original = &original.nodes[n];
                    let point = &mut trial.nodes[n];
                    point.x = retract(original.x, point.x);
                    point.y = retract(original.y, point.y);
                }
            }
            if let Some(k) = edges[i].slot {
                for coordinate in 2..6 {
                    let old = original.cubics[k].points[coordinate];
                    let current = &mut trial.cubics[k].points[coordinate];
                    *current = retract(old, *current);
                }
            }
        }
        for (k, c) in trial.cubics.iter_mut().enumerate() {
            for (a, n) in endpoints[k].into_iter().enumerate() {
                let pt = &trial.nodes[n];
                let offset = 6 * a;
                let x = original.cubics[k].points[offset] + (pt.x - original.nodes[n].x);
                let y = original.cubics[k].points[offset + 1] + (pt.y - original.nodes[n].y);
                rejected[k] |= x.to_bits() != c.points[offset].to_bits()
                    || y.to_bits() != c.points[offset + 1].to_bits();
                c.points[offset] = x;
                c.points[offset + 1] = y;
            }
            if rejected[k] {
                edges[k] = Edge::new(cubic(&c.points), Some(k))?;
            }
        }
        for (i, &[a, b]) in lines.iter().enumerate() {
            let k = trial.cubics.len() + i;
            rejected[k] |= retracted[a] || retracted[b];
            if rejected[k] {
                edges[k] = line_edge(trial, [a, b])?;
            }
        }
        update_sweep_order(&edges, &mut order, &rejected);
        // Unchanged accepted spans can only acquire a new conflict with a changed span.
        pending = Some(rejected);
    }
    Some(())
}
