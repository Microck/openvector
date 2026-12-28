//! Port of `src/smoothing-repair.mjs`. Trusted prepared-state kernel: the
//! complete smoother owns geometry, points and byte penalties; nearby
//! associations stay fixed while coordinates move.
use crate::contours::Geometry;
use serde_json::{json, Value};

type P = [f64; 2];

fn unit_direction(mut x: f64, mut y: f64) -> P {
    let length = (y * y + x * x).sqrt();
    if length > 0.0 { let inverse = 1.0 / length; x *= inverse; y = inverse * y; }
    [x, y]
}

fn joint_direction(previous: P, current: P, following: P) -> P {
    let incoming = unit_direction(previous[0] - current[0], previous[1] - current[1]);
    let outgoing = unit_direction(following[0] - current[0], following[1] - current[1]);
    let mut x = incoming[1] + -outgoing[1]; let mut y = -incoming[0] + outgoing[0];
    let sum_x = outgoing[0] + incoming[0]; let sum_y = outgoing[1] + incoming[1];
    if y * y + x * x < sum_y * sum_y + sum_x * sum_x {
        x = sum_x; y = sum_y;
        if outgoing[1] * incoming[0] - incoming[1] * outgoing[0] > 0.0 { x = -x; y = -y; }
    }
    unit_direction(x, y)
}

fn winding_contribution(origin: P, direction: P, first: P, last: P) -> i64 {
    let denominator = (last[1] - first[1]) * direction[0] - (last[0] - first[0]) * direction[1];
    if denominator != 0.0 {
        if ((last[1] - origin[1]) * direction[0] - (last[0] - origin[0]) * direction[1]).abs() < 0.0001 ||
            ((first[1] - origin[1]) * direction[0] - (first[0] - origin[0]) * direction[1]).abs() < 0.0001 {
            return if denominator <= 0.0 { -1 } else { 1 };
        }
        let along_ray = (last[0] - first[0]) * (origin[1] - first[1]) - (last[1] - first[1]) * (origin[0] - first[0]);
        let along_edge = (origin[1] - first[1]) * direction[0] - (origin[0] - first[0]) * direction[1];
        if denominator <= 0.0 {
            if along_ray <= 0.0 && along_edge < 0.0 && denominator < along_edge { return -2; }
        } else if along_ray >= 0.0 && along_edge > 0.0 && along_edge < denominator { return 2; }
    }
    0
}

const CONTACT: f64 = 0.0001;

fn on_segment(point: P, first: P, last: P, direction: P) -> bool {
    let dx = point[0] - first[0]; let dy = point[1] - first[1];
    if (dy * direction[0] - dx * direction[1]).abs() >= CONTACT { return false; }
    let projection = dy * direction[1] + dx * direction[0];
    let outside = projection < 0.0 || ((last[1] - first[1]) * (last[1] - first[1]) + (last[0] - first[0]) * (last[0] - first[0])).sqrt() < projection;
    !(outside && dy * dy + dx * dx >= CONTACT * CONTACT &&
        (point[1] - last[1]) * (point[1] - last[1]) + (point[0] - last[0]) * (point[0] - last[0]) >= CONTACT * CONTACT)
}

fn crossing(first: P, last: P, other_first: P, other_last: P) -> i64 {
    // on_segment admits points within 1e-4 of an edge or either endpoint.
    // Outside their expanded bounds, even a near contact is impossible.
    for axis in 0..2 {
        let a = first[axis];
        let b = last[axis];
        let c = other_first[axis];
        let d = other_last[axis];
        if a.max(b) + 2. * CONTACT < c.min(d) || c.max(d) + 2. * CONTACT < a.min(b) {
            return 0;
        }
    }
    let mut denominator = (other_last[1] - other_first[1]) * (last[0] - first[0]) - (other_last[0] - other_first[0]) * (last[1] - first[1]);
    if denominator == 0.0 { return 0; }
    let sign = if denominator >= 0.0 { 1 } else { -1 };
    let direction = unit_direction(last[0] - first[0], last[1] - first[1]);
    let other_direction = unit_direction(other_last[0] - other_first[0], other_last[1] - other_first[1]);
    if on_segment(first, other_first, other_last, other_direction) || on_segment(last, other_first, other_last, other_direction) ||
        on_segment(other_first, first, last, direction) || on_segment(other_last, first, last, direction) { return sign; }
    let mut first_numerator = (other_last[0] - other_first[0]) * (first[1] - other_first[1]) - (other_last[1] - other_first[1]) * (first[0] - other_first[0]);
    let mut last_numerator = (last[0] - first[0]) * (first[1] - other_first[1]) - (last[1] - first[1]) * (first[0] - other_first[0]);
    if denominator < 0.0 { denominator = -denominator; first_numerator = -first_numerator; last_numerator = -last_numerator; }
    if first_numerator > 0.0 && first_numerator < denominator && last_numerator > 0.0 && last_numerator < denominator { sign * 2 } else { 0 }
}

/// Adjacent edges meet at one node; native 0x4811a0 compares the four
/// normalized rays around that joint.
fn adjacent_crossing(first: P, following: P, other_first: P, other_following: P, joint: P) -> i64 {
    let u = |p: P| unit_direction(p[0] - joint[0], p[1] - joint[1]);
    crossing(u(first), u(following), u(other_first), u(other_following))
}

fn edge_crossings(regions: &[crate::contours::Region], nearby_edges: &[Vec<[usize; 2]>],
    points: &[P], region_id: usize, sample: usize) -> (i64, i64) {
    let contour = &regions[region_id].contour;
    let count = contour.len();
    let first = contour[sample];
    let last = contour[(sample + 1) % count];
    let (mut signed, mut absolute) = (0i64, 0i64);
    for &[other_id, other_sample] in &nearby_edges[first] {
        let other = &regions[other_id].contour; let oc = other.len();
        let other_first = other[other_sample]; let other_last = other[(other_sample + 1) % oc];
        if last == other_last && region_id == other_id {
            let c = adjacent_crossing(points[first], points[contour[(sample + 2) % count]],
                points[other_first], points[other[(other_sample + 2) % oc]], points[last]);
            absolute += c.abs(); signed += c;
        } else if first != other_first && first != other_last && last != other_first && last != other_last {
            let c = crossing(points[first], points[last], points[other_first], points[other_last]);
            absolute += c.abs();
            if region_id == other_id { signed += c; }
        }
    }
    (signed, absolute)
}

#[derive(Clone, Copy, Debug)]
struct IndexedEdge {
    region: usize,
    sample: usize,
    bounds: [f64; 4],
}

#[derive(Clone, Debug)]
struct EdgeBranch {
    bounds: [f64; 4],
    start: usize,
    end: usize,
    children: Option<[usize; 2]>,
}

#[derive(Clone, Debug)]
struct RepairIndex {
    edges: Vec<IndexedEdge>,
    branches: Vec<EdgeBranch>,
    contour_lengths: Vec<usize>,
}

fn bounds_overlap(a: [f64; 4], b: [f64; 4]) -> bool {
    !(a[2] + 2. * CONTACT < b[0] || b[2] + 2. * CONTACT < a[0]
        || a[3] + 2. * CONTACT < b[1] || b[3] + 2. * CONTACT < a[1])
}

impl RepairIndex {
    fn new(regions: &[crate::contours::Region], points: &[P]) -> Self {
        let mut edges = Vec::with_capacity(regions.iter().map(|r| r.contour.len()).sum());
        for (region, r) in regions.iter().enumerate() {
            for sample in 0..r.contour.len() {
                let a = points[r.contour[sample]];
                let b = points[r.contour[(sample + 1) % r.contour.len()]];
                edges.push(IndexedEdge { region, sample,
                    bounds: [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])] });
            }
        }
        // Median halves produce at most this many leaves. Reserve once so
        // rebuilding millions of segments never holds two branch buffers.
        let branch_capacity = if edges.is_empty() { 0 }
            else { 2 * edges.len().div_ceil(8).next_power_of_two() - 1 };
        let mut index = Self { branches: Vec::with_capacity(branch_capacity), edges,
            contour_lengths: regions.iter().map(|r| r.contour.len()).collect() };
        if !index.edges.is_empty() { index.build(0, index.edges.len()); }
        index
    }

    fn matches_shape(&self, regions: &[crate::contours::Region]) -> bool {
        self.contour_lengths.len() == regions.len()
            && self.contour_lengths.iter().zip(regions).all(|(&length, region)| length == region.contour.len())
    }

    fn refit(&mut self, regions: &[crate::contours::Region], points: &[P]) {
        for edge in &mut self.edges {
            let contour = &regions[edge.region].contour;
            let a = points[contour[edge.sample]];
            let b = points[contour[(edge.sample + 1) % contour.len()]];
            edge.bounds = [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])];
        }
        // Children were appended after parents, so reverse order refits every
        // child before its parent without changing the partition topology.
        for id in (0..self.branches.len()).rev() {
            let node = &self.branches[id];
            let bounds = if let Some([left, right]) = node.children {
                let a = self.branches[left].bounds;
                let b = self.branches[right].bounds;
                [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
            } else {
                let mut bounds = self.edges[node.start].bounds;
                for edge in &self.edges[node.start + 1..node.end] {
                    for axis in 0..2 {
                        bounds[axis] = bounds[axis].min(edge.bounds[axis]);
                        bounds[axis + 2] = bounds[axis + 2].max(edge.bounds[axis + 2]);
                    }
                }
                bounds
            };
            self.branches[id].bounds = bounds;
        }
    }

    fn build(&mut self, start: usize, end: usize) -> usize {
        let mut bounds = self.edges[start].bounds;
        for edge in &self.edges[start + 1..end] {
            for axis in 0..2 {
                bounds[axis] = bounds[axis].min(edge.bounds[axis]);
                bounds[axis + 2] = bounds[axis + 2].max(edge.bounds[axis + 2]);
            }
        }
        let id = self.branches.len();
        self.branches.push(EdgeBranch { bounds, start, end, children: None });
        if end - start > 8 {
            let axis = usize::from(bounds[3] - bounds[1] > bounds[2] - bounds[0]);
            let middle = (start + end) / 2;
            self.edges[start..end].select_nth_unstable_by(middle - start, |a, b| {
                (a.bounds[axis] + a.bounds[axis + 2]).total_cmp(&(b.bounds[axis] + b.bounds[axis + 2]))
            });
            let left = self.build(start, middle);
            let right = self.build(middle, end);
            self.branches[id].children = Some([left, right]);
        }
        id
    }

    fn query<'a>(&'a self, branch: usize, bounds: [f64; 4], found: &mut Vec<&'a IndexedEdge>) {
        let node = &self.branches[branch];
        if !bounds_overlap(bounds, node.bounds) { return; }
        if let Some([left, right]) = node.children {
            self.query(left, bounds, found);
            self.query(right, bounds, found);
        } else {
            found.extend(self.edges[node.start..node.end].iter().filter(|edge| bounds_overlap(bounds, edge.bounds)));
        }
    }

    /// Signed and absolute crossings of every edge, by region and sample. The edges of
    /// a leaf lie close together, so one search of the tree serves them all.
    fn crossings(&self, regions: &[crate::contours::Region], nearby: &[Vec<[usize; 2]>], points: &[P]) -> Vec<Vec<(i64, i64)>> {
        let leaf = |node: &EdgeBranch| {
            let mut candidates = Vec::new();
            self.query(0, node.bounds, &mut candidates);
            self.edges[node.start..node.end].iter()
                .map(|edge| (edge.region, edge.sample, Self::edge(edge, &candidates, regions, nearby, points)))
                .filter(|&(_, _, counts)| counts != (0, 0)).collect::<Vec<_>>()
        };
        let leaves = |node: &&EdgeBranch| node.children.is_none();
        #[cfg(not(target_arch = "wasm32"))]
        let crossed: Vec<_> = {
            use rayon::prelude::*;
            self.branches.par_iter().filter(leaves).flat_map_iter(leaf).collect()
        };
        #[cfg(target_arch = "wasm32")]
        let crossed: Vec<_> = self.branches.iter().filter(leaves).flat_map(leaf).collect();
        let mut counts: Vec<_> = self.contour_lengths.iter().map(|&n| vec![(0, 0); n]).collect();
        for (region, sample, count) in crossed { counts[region][sample] = count; }
        counts
    }

    fn edge(edge: &IndexedEdge, candidates: &[&IndexedEdge], regions: &[crate::contours::Region],
        nearby: &[Vec<[usize; 2]>], points: &[P]) -> (i64, i64) {
        let (region, sample) = (edge.region, edge.sample);
        let contour = &regions[region].contour;
        let first = contour[sample];
        let last = contour[(sample + 1) % contour.len()];
        let (a, b) = (points[first], points[last]);
        let (mut signed, mut absolute) = (0, 0);
        for found in candidates.iter().filter(|found| bounds_overlap(edge.bounds, found.bounds)) {
            let other = &regions[found.region].contour;
            let other_first = other[found.sample];
            let other_last = other[(found.sample + 1) % other.len()];
            let c = if last == other_last && region == found.region {
                adjacent_crossing(a, points[contour[(sample + 2) % contour.len()]],
                    points[other_first], points[other[(found.sample + 2) % other.len()]], b)
            } else if first != other_first && first != other_last && last != other_first && last != other_last {
                crossing(a, b, points[other_first], points[other_last])
            } else { 0 };
            if c != 0 {
                // Caller associations can repeat. Their multiplicity is part of
                // the directed count, even though each indexed edge occurs once.
                let copies = nearby[first].iter().filter(|&&id| id == [found.region, found.sample]).count() as i64;
                absolute += c.abs() * copies;
                if region == found.region { signed += c * copies; }
            }
        }
        (signed, absolute)
    }
}

/// Mutable view of the smoother's shared state.
pub struct RepairView<'a> { pub geometry: &'a mut Geometry, pub penalty_counts: &'a mut [u8], pub points: &'a [P] }

#[derive(Clone, Debug, PartialEq)]
pub struct RepairNodeState { pub flags: Vec<u8>, pub penalty_counts: Vec<u8> }

#[derive(Clone, Debug)]
pub struct ContourRepair<'a> { nearby_edges: &'a [Vec<[usize; 2]>], probe_directions: Vec<P>, windings: Vec<i32>, index: Option<RepairIndex> }

impl<'a> ContourRepair<'a> {
    // Neighborhoods are fixed for the smoothing run; repair only reads them.
    pub fn new(region_count: usize, nearby_edges: &'a [Vec<[usize; 2]>]) -> Self {
        ContourRepair { nearby_edges, probe_directions: vec![[0.0, 0.0]; region_count], windings: vec![0; region_count], index: None }
    }

    fn seed_winding(&mut self, s: &RepairView, region_id: usize, sample: usize) -> i32 {
        let contour = &s.geometry.regions[region_id].contour; let count = contour.len(); let points = s.points;
        let direction = joint_direction(points[contour[(sample + count - 1) % count]], points[contour[sample]], points[contour[(sample + 1) % count]]);
        self.probe_directions[region_id] = direction;
        let mut sum = 0i64;
        for edge in sample + 2..sample + count {
            sum += winding_contribution(points[contour[sample]], direction, points[contour[(edge - 1) % count]], points[contour[edge % count]]);
        }
        if sum % 2 != 0 { sum = 0; }
        (2 - sum) as i32
    }

    fn mark(s: &mut RepairView, node: usize) -> i64 {
        let flags = &mut s.geometry.nodes[node].flags;
        let changed = if *flags & 2 == 0 { 1 } else { 0 };
        *flags |= 0x16;
        s.penalty_counts[node] = 3;
        changed
    }

    pub fn region(&mut self, s: &mut RepairView, region_id: usize) -> i64 {
        self.apply_region(s, region_id, None)
    }

    fn apply_region(&mut self, s: &mut RepairView, region_id: usize, crossings: Option<&[(i64, i64)]>) -> i64 {
        self.windings[region_id] = self.seed_winding(s, region_id, 0);
        let contour = s.geometry.regions[region_id].contour.clone(); let count = contour.len(); let points = s.points;
        for &node in &contour { s.geometry.nodes[node].flags &= 0xf0; }
        let (mut changed, mut accumulated, mut consecutive) = (0i64, 0i64, 0i64);
        for sample in 0..count {
            let first = contour[sample]; let last = contour[(sample + 1) % count];
            let (signed, absolute) = crossings.map_or_else(
                || edge_crossings(&s.geometry.regions, self.nearby_edges, points, region_id, sample),
                |counts| counts[sample],
            );
            accumulated += signed;
            if absolute == 0 {
                if self.windings[region_id] as i64 + accumulated == 0 {
                    s.geometry.nodes[last].flags |= 4;
                    consecutive = 0;
                } else {
                    changed += Self::mark(s, last);
                    consecutive += 1;
                    if consecutive > 20 {
                        self.windings[region_id] = self.seed_winding(s, region_id, sample);
                        accumulated = 0;
                        consecutive = -2147483647;
                    }
                }
            } else {
                changed += Self::mark(s, first);
                changed += Self::mark(s, last);
            }
        }
        changed
    }

    pub fn decay(&mut self, s: &mut RepairView) -> i64 {
        let mut changed = 0;
        for count in s.penalty_counts.iter_mut() { if *count > 1 { *count -= 1; changed += 1; } }
        changed
    }

    pub fn node_state(s: &RepairView) -> RepairNodeState {
        RepairNodeState { flags: s.geometry.nodes.iter().map(|n| n.flags).collect(), penalty_counts: s.penalty_counts.to_vec() }
    }

    fn repair_regions(&mut self, s: &mut RepairView, ids: impl Iterator<Item = usize> + Clone) -> i64 {
        #[cfg(not(target_arch = "wasm32"))]
        if s.points.len() >= 1024 && ids.clone().map(|i| s.geometry.regions[i].contour.len()).sum::<usize>() >= 1024
            && rayon::current_num_threads() > 1 {
            use rayon::prelude::*;
            let ids: Vec<_> = ids.collect();
            // Coordinates are fixed for the repair pass. Only publishing the flags
            // and penalties depends on the order of shared nodes.
            let crossings: Vec<Vec<_>> = ids.par_iter().map(|&id| {
                (0..s.geometry.regions[id].contour.len()).into_par_iter().with_min_len(128)
                    .map(|sample| edge_crossings(&s.geometry.regions, self.nearby_edges, s.points, id, sample))
                    .collect()
            }).collect();
            return ids.into_iter().zip(crossings).map(|(id, counts)| self.apply_region(s, id, Some(&counts))).sum();
        }
        ids.map(|id| self.region(s, id)).sum()
    }

    pub fn invalid(&mut self, s: &mut RepairView, identifiers: &[i32]) -> bool {
        self.repair_regions(s, identifiers.iter().map(|&id| id as usize)) > 0
    }

    pub fn all(&mut self, s: &mut RepairView) -> i64 {
        let decayed = self.decay(s);
        // Solver coordinates can become nonfinite after coincident endpoints.
        // Such bounds cannot prune candidates; retain directed evaluation.
        if s.points.iter().flatten().any(|value| !value.is_finite()) {
            self.index = None;
            return decayed + self.repair_regions(s, 0..s.geometry.regions.len());
        }
        // One entry per segment bounds memory even for arbitrarily long spans.
        // Coordinates remain fixed until all counts have been published.
        if self.index.as_ref().is_none_or(|index| !index.matches_shape(&s.geometry.regions)) {
            // Release old storage before allocation when geometry shape changes.
            self.index = None;
            self.index = Some(RepairIndex::new(&s.geometry.regions, s.points));
        } else {
            self.index.as_mut().unwrap().refit(&s.geometry.regions, s.points);
        }
        let crossings = self.index.as_ref().unwrap().crossings(&s.geometry.regions, self.nearby_edges, s.points);
        decayed + crossings.into_iter().enumerate()
            .map(|(id, counts)| self.apply_region(s, id, Some(&counts))).sum::<i64>()
    }

    /// `{flags, penaltyCounts, probeDirections, windings}` as in the JS snapshot.
    pub fn snapshot(&self, s: &RepairView) -> Value {
        let n = Self::node_state(s);
        json!({"flags": n.flags, "penaltyCounts": n.penalty_counts,
            "probeDirections": self.probe_directions.iter().map(|d| d.to_vec()).collect::<Vec<_>>(), "windings": self.windings})
    }
}

#[cfg(test)]
mod indexed_repair_tests {
    use super::*;
    use crate::contours::{Node, Region};

    fn geometry(points: &[P], contours: Vec<Vec<usize>>) -> Geometry {
        Geometry {
            nodes: points.iter().map(|p| Node { x: p[0], y: p[1], kind: 0, flags: 0 }).collect(),
            regions: contours.into_iter().map(|contour| Region {
                pixel_count: 1, color_index: 0, bgra: [0; 4], parent: -1,
                contour, boundary: Vec::new(), neighbors: Vec::new(),
            }).collect(),
        }
    }

    fn check(mut g: Geometry, points: &[P], seed: usize) {
        let all: Vec<_> = g.regions.iter().enumerate().flat_map(|(id, r)|
            (0..r.contour.len()).map(move |sample| [id, sample])).collect();
        let nearby: Vec<Vec<_>> = (0..points.len()).map(|node| all.iter().enumerate()
            .flat_map(|(i, &edge)| std::iter::repeat_n(edge, (i + node + seed) % 4)).collect()).collect();
        if points.iter().flatten().all(|v| v.is_finite()) {
            let counts = RepairIndex::new(&g.regions, points).crossings(&g.regions, &nearby, points);
            for (id, r) in g.regions.iter().enumerate() {
                for sample in 0..r.contour.len() {
                    assert_eq!(counts[id][sample],
                        edge_crossings(&g.regions, &nearby, points, id, sample), "seed={seed} region={id} sample={sample}");
                }
            }
        }
        let mut reference_g = g.clone();
        let mut penalties = vec![3; points.len()];
        let mut reference_penalties = penalties.clone();
        let mut indexed = ContourRepair::new(g.regions.len(), &nearby);
        let mut reference = ContourRepair::new(g.regions.len(), &nearby);
        let mut moved = points.to_vec();
        for pass in 0..3 {
            for (id, p) in moved.iter_mut().enumerate() {
                p[0] += pass as f64 * ((id % 5) as f64 - 2.) * 0.1;
                p[1] -= pass as f64 * ((id % 3) as f64 - 1.) * 0.2;
            }
            if pass == 1 {
                for (a, b) in g.regions.iter_mut().zip(&mut reference_g.regions) {
                    a.contour.reverse();
                    b.contour.reverse();
                }
            }
            let mut view = RepairView { geometry: &mut g, penalty_counts: &mut penalties, points: &moved };
            let mut original = RepairView { geometry: &mut reference_g, penalty_counts: &mut reference_penalties, points: &moved };
            let expected = reference.decay(&mut original)
                + reference.repair_regions(&mut original, 0..indexed.windings.len());
            assert_eq!(indexed.all(&mut view), expected);
            assert_eq!(indexed.snapshot(&view), reference.snapshot(&original));
        }
    }

    #[test]
    fn indexed_repair_matches_directed_neighborhoods_and_state() {
        let mut random = 17u64;
        for seed in 0..64 {
            let mut next = || {
                random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
                ((random >> 32) % 10000) as usize
            };
            let points: Vec<P> = (0..64).map(|_| [next() as f64 / 100., next() as f64 / 100.]).collect();
            let contours = (0..8).map(|_| (0..12).map(|_| next() % points.len()).collect()).collect();
            check(geometry(&points, contours), &points, seed);
        }
    }

    #[test]
    fn indexed_repair_preserves_contacts_shared_nodes_and_long_spans() {
        for offset in [-CONTACT * 2.1, -CONTACT, -CONTACT * 0.5,
            0., CONTACT * 0.5, CONTACT, CONTACT * 1.5, CONTACT * 2., CONTACT * 2.1] {
            let points = [[-1e9, 0.], [1e9, 0.], [0., -1.], [0., 1.],
                [1., offset], [2., offset], [0., 0.], [-1., -1.], [1., 1.]];
            for reverse in [false, true] {
                let mut contours = vec![vec![0, 1, 2, 3], vec![4, 5, 6, 7],
                    vec![2, 6, 3, 6, 8, 7], vec![6, 6, 5]];
                if reverse { for contour in &mut contours { contour.reverse(); } }
                check(geometry(&points, contours), &points, usize::from(reverse));
            }
        }
        check(geometry(&[], Vec::new()), &[], 0);
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let points = [[0., 0.], [invalid, 0.], [1., 1.], [0., 1.]];
            check(geometry(&points, vec![vec![0, 1, 2, 3]]), &points, 0);
        }
    }

    #[test]
    fn index_shape_changes_and_refit_match_direct_counts() {
        let points = [[0., 0.], [1., 0.], [1., 1.], [0., 1.], [0.5, -1.]];
        let mut g = geometry(&points, vec![vec![0, 1, 2, 3]]);
        let mut index = RepairIndex::new(&g.regions, &points);
        for pass in 0..4 {
            if pass == 1 { g.regions[0].contour.reverse(); }
            if pass == 2 { g.regions[0].contour.push(4); }
            if pass == 3 { g.regions.push(g.regions[0].clone()); }
            assert_eq!(index.matches_shape(&g.regions), pass < 2);
            if index.matches_shape(&g.regions) { index.refit(&g.regions, &points); }
            else { index = RepairIndex::new(&g.regions, &points); }
            let all: Vec<_> = g.regions.iter().enumerate().flat_map(|(id, r)|
                (0..r.contour.len()).map(move |sample| [id, sample])).collect();
            let nearby = vec![all; points.len()];
            let counts = index.crossings(&g.regions, &nearby, &points);
            for (id, r) in g.regions.iter().enumerate() {
                for sample in 0..r.contour.len() {
                    assert_eq!(counts[id][sample],
                        edge_crossings(&g.regions, &nearby, &points, id, sample));
                }
            }
        }
    }
}
