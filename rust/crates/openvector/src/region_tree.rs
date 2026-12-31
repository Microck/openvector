//! Connected region merging with a paint and contour description cost.
use crate::region_data::Raster;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap};
type Channels = [f64; 4];
#[cfg(test)]
#[path = "region-tree-frozen-oracle.rs"]
mod frozen_oracle;
#[derive(Clone, Copy)]
struct CodingCost {
    noise_variance: f64,
    region_bits: f64,
    ramp_bits: f64,
    /// A ramp must span more than two samples. See `partition`.
    resolved: bool,
}
fn energy(p: Channels) -> f64 {
    (0..3).map(|i| p[i] * p[i] + (p[i] - p[3]).powi(2)).sum()
}
#[derive(Clone, Copy, Default)]
struct SpatialMoments {
    weight: f64,
    position: [f64; 2],
    covariance: [f64; 3],
    paint: [[f64; 3]; 2],
}
impl SpatialMoments {
    fn sample(&mut self, x: usize, y: usize, weight: f64) {
        self.weight += weight;
        let (x, y) = (x as f64, y as f64);
        self.position[0] += weight * x;
        self.position[1] += weight * y;
        self.covariance[0] += weight * x * x;
        self.covariance[1] += weight * x * y;
        self.covariance[2] += weight * y * y;
    }
    fn center(&mut self) {
        for (j, (a, b)) in [(0, 0), (0, 1), (1, 1)].into_iter().enumerate() {
            self.covariance[j] -= self.position[a] * self.position[b] / self.weight;
        }
    }
    fn joined(a: &Node, b: &Node, weight: f64, paint: Channels) -> Self {
        let dxy: [f64; 2] = std::array::from_fn(|i| {
            a.spatial.position[i] / a.spatial.weight - b.spatial.position[i] / b.spatial.weight
        });
        Self {
            weight: a.spatial.weight + b.spatial.weight,
            position: std::array::from_fn(|i| a.spatial.position[i] + b.spatial.position[i]),
            covariance: std::array::from_fn(|i| {
                let (x, y) = [(0, 0), (0, 1), (1, 1)][i];
                a.spatial.covariance[i] + b.spatial.covariance[i] + weight * dxy[x] * dxy[y]
            }),
            // Project the dual-matte observations onto the three channels that
            // a constant-alpha color ramp can explain. Alpha residuals remain.
            paint: std::array::from_fn(|i| {
                std::array::from_fn(|c| {
                    a.spatial.paint[i][c]
                        + b.spatial.paint[i][c]
                        + weight * dxy[i] * (paint[c] - 0.5 * paint[3])
                })
            }),
        }
    }
    fn bits(&self, n: usize, scatter: f64, prior: CodingCost) -> f64 {
        let flat = Node::loss(n, scatter, prior.noise_variance);
        let [xx, xy, yy] = self.covariance;
        if xx.max(yy) <= 0. {
            return flat;
        }
        let (a, b, u, v) = if xx >= yy {
            (xx, yy, self.paint[0], self.paint[1])
        } else {
            (yy, xx, self.paint[1], self.paint[0])
        };
        let determinant = a * b - xy * xy;
        // Two columns of samples have this spread, whatever their length.
        let unresolved = |spread: f64| prior.resolved && spread <= 0.25 * self.weight * (1. + 1e-9);
        if unresolved(a) {
            return flat;
        }
        let x = u.map(|v| v / a.sqrt());
        let y = if determinant > a * b * f64::EPSILON && !unresolved(determinant / a) {
            std::array::from_fn(|c| (v[c] - xy * u[c] / a) / (determinant / a).sqrt())
        } else {
            [0.; 3]
        };
        let dot = |u: [f64; 3], v: [f64; 3]| (0..3).map(|c| u[c] * v[c]).sum::<f64>();
        let (p, q, r) = (dot(x, x), dot(x, y), dot(y, y));
        // Twice the leading squared singular value is the explained variance
        // of the best one-axis RGB ramp, summed over the two backgrounds.
        let explained = p + r + libm::hypot(p - r, 2. * q);
        flat.min(
            Node::loss(n, (scatter - explained).max(0.), prior.noise_variance) + prior.ramp_bits,
        )
    }
}

// Four-connected plateaus usually have at most four neighbors. IDs fit in
// u32, as does a boundary's share of the raster's 2wh-w-h grid edges.
enum Neighbors {
    Inline { entries: [(u32, u32); 4], len: u8 },
    Tree(BTreeMap<u32, u32>),
}

impl Default for Neighbors {
    fn default() -> Self {
        Self::Inline { entries: [(0, 0); 4], len: 0 }
    }
}

impl Neighbors {
    fn len(&self) -> usize {
        match self {
            Self::Inline { len, .. } => usize::from(*len),
            Self::Tree(tree) => tree.len(),
        }
    }

    fn get(&self, id: usize) -> Option<u32> {
        let id = id as u32;
        match self {
            Self::Inline { entries, len } => entries[..usize::from(*len)]
                .iter().find(|entry| entry.0 == id).map(|entry| entry.1),
            Self::Tree(tree) => tree.get(&id).copied(),
        }
    }

    fn add(&mut self, id: usize, length: u32) -> u32 {
        let id = id as u32;
        match self {
            Self::Inline { entries, len } => {
                let used = usize::from(*len);
                let at = entries[..used].partition_point(|entry| entry.0 < id);
                if at < used && entries[at].0 == id {
                    entries[at].1 += length;
                    return entries[at].1;
                }
                if used < entries.len() {
                    entries.copy_within(at..used, at + 1);
                    entries[at] = (id, length);
                    *len += 1;
                } else {
                    let mut tree = BTreeMap::from(*entries);
                    tree.insert(id, length);
                    *self = Self::Tree(tree);
                }
                length
            }
            Self::Tree(tree) => {
                let entry = tree.entry(id).or_default();
                *entry += length;
                *entry
            }
        }
    }

    fn remove(&mut self, id: usize) {
        let id = id as u32;
        match self {
            Self::Inline { entries, len } => {
                let used = usize::from(*len);
                if let Some(at) = entries[..used].iter().position(|entry| entry.0 == id) {
                    entries.copy_within(at + 1..used, at);
                    *len -= 1;
                }
            }
            Self::Tree(tree) => { tree.remove(&id); }
        }
    }

    fn visit_from(&self, lower: usize, mut visit: impl FnMut(usize, u32)) {
        let lower = lower as u32;
        match self {
            Self::Inline { entries, len } => {
                for &(id, length) in &entries[..usize::from(*len)] {
                    if id >= lower { visit(id as usize, length); }
                }
            }
            Self::Tree(tree) => {
                for (&id, &length) in tree.range(lower..) { visit(id as usize, length); }
            }
        }
    }
}

#[derive(Default)]
struct Node {
    spatial: SpatialMoments,
    n: usize,
    sum: Channels,
    scatter: f64,
    neighbors: Neighbors,
    revision: usize,
    bits: f64,
}
impl Node {
    fn loss(n: usize, s: f64, variance: f64) -> f64 {
        let n = n as f64;
        3. * n * libm::log2(1. + s / (6. * n * variance))
    }
    fn joint(&self, b: &Self) -> (usize, Channels, f64, SpatialMoments) {
        let n = self.n + b.n;
        let delta = std::array::from_fn(|i| self.sum[i] / self.spatial.weight - b.sum[i] / b.spatial.weight);
        let weight = self.spatial.weight * b.spatial.weight / (self.spatial.weight + b.spatial.weight);
        (
            n,
            std::array::from_fn(|i| self.sum[i] + b.sum[i]),
            self.scatter + b.scatter + weight * energy(delta),
            SpatialMoments::joined(self, b, weight, delta),
        )
    }
    fn gain(&self, b: &Self, length: usize, prior: CodingCost) -> f64 {
        let (n, _, scatter, spatial) = self.joint(b);
        prior.region_bits + 2. * length as f64 + self.bits + b.bits
            - spatial.bits(n, scatter, prior)
    }
}
#[derive(PartialEq)]
struct Pair {
    gain: f64,
    a: u32,
    b: u32,
    rev: [u32; 2],
}
impl Pair {
    fn is_live(&self, parent: &[usize]) -> bool {
        let (a, b) = (self.a as usize, self.b as usize);
        parent[a] == a && parent[b] == b
    }
}
impl Eq for Pair {}
impl Ord for Pair {
    fn cmp(&self, b: &Self) -> Ordering {
        self.gain
            .total_cmp(&b.gain)
            .then_with(|| b.a.cmp(&self.a))
            .then_with(|| b.b.cmp(&self.b))
            .then_with(|| self.rev.cmp(&b.rev))
    }
}
impl PartialOrd for Pair {
    fn partial_cmp(&self, b: &Self) -> Option<Ordering> {
        Some(self.cmp(b))
    }
}

// Only the highest occupied range needs a heap. By the time a lower
// range is reached many of its pairs have lost an endpoint, so they
// never need to be ordered. The range width has no effect on ranking.
struct MergeQueue {
    pending: Vec<Vec<Pair>>,
    active: BinaryHeap<Pair>,
}

impl MergeQueue {
    const RANGES_PER_BIT: usize = 8;

    fn new() -> Self {
        Self {
            pending: (0..128 * Self::RANGES_PER_BIT).map(|_| Vec::new()).collect(),
            active: BinaryHeap::new(),
        }
    }

    fn push(&mut self, pair: Pair) {
        let bucket = (pair.gain * Self::RANGES_PER_BIT as f64) as usize;
        if let Some(pending) = self.pending.get_mut(bucket) {
            pending.push(pair);
        } else {
            // Gains may increase after a merge. All events at or above the
            // current range compete immediately, using the full Pair order.
            self.active.push(pair);
        }
    }

    fn pop(&mut self, parent: &[usize]) -> Option<Pair> {
        while self.active.is_empty() {
            let mut range = self.pending.pop()?;
            if range.is_empty() {
                continue;
            }
            range.retain(|pair| pair.is_live(parent));
            self.active = BinaryHeap::from(range);
        }
        self.active.pop()
    }

    fn retain_live(&mut self, parent: &[usize]) {
        self.active.retain(|pair| pair.is_live(parent));
        for range in &mut self.pending {
            range.retain(|pair| pair.is_live(parent));
        }
    }
}

fn enqueue(
    nodes: &[Node],
    queue: &mut MergeQueue,
    a: usize,
    b: usize,
    length: u32,
    prior: CodingCost,
) {
    let (a, b) = (a.min(b), a.max(b));
    let gain = nodes[a].gain(&nodes[b], length as usize, prior);
    if gain > 0. {
        queue.push(Pair {
            gain,
            // Raster size is bounded by INT32_MAX. IDs and merge revisions
            // therefore fit exactly without changing event ordering.
            a: a as u32,
            b: b as u32,
            rev: [nodes[a].revision as u32, nodes[b].revision as u32],
        });
    }
}
/// Variance of rounding each channel to the nearest byte.
pub(super) const BYTE_VARIANCE: f64 = 1. / 12.;

pub(super) fn noise_variance(r: Raster<'_>) -> f64 {
    // The diagonal Haar detail cancels affine ramps. Estimate the noise
    // from the nonconstant 2-by-2 supports, including quantization variance.
    let mut details = Vec::new();
    for y in (1..r.height).step_by(2) {
        for x in (1..r.width).step_by(2) {
            let i = y * r.width + x;
            let d: Channels = std::array::from_fn(|c| {
                0.5 * (r.bgra[4 * i + c] as f64 + r.bgra[4 * (i - r.width - 1) + c] as f64
                    - r.bgra[4 * (i - 1) + c] as f64
                    - r.bgra[4 * (i - r.width) + c] as f64)
            });
            let e = energy(d) / 6.;
            if e > 0. {
                details.push(e);
            }
        }
    }
    let mid = details.len() / 2;
    if details.is_empty() {
        BYTE_VARIANCE
    } else {
        *details.select_nth_unstable_by(mid, f64::total_cmp).1 + BYTE_VARIANCE
    }
}

pub(super) fn partition(
    r: Raster<'_>,
    progress: &mut impl FnMut(usize, usize) -> Result<(), String>,
) -> Result<Vec<i32>, String> {
    partition_with_noise(r, None, progress)
}

pub(super) fn partition_with_noise(
    r: Raster<'_>,
    noise: Option<&crate::jpeg_partition::BlockNoise>,
    progress: &mut impl FnMut(usize, usize) -> Result<(), String>,
) -> Result<Vec<i32>, String> {
    let count = r.width * r.height;
    // A block's shared rounding error cancels out of the diagonal
    // detail. Weight the color and position moments by relative precision
    // while still charging for every pixel the region must describe.
    let noise_variance = noise.map_or_else(|| noise_variance(r), |grid| grid.variance);
    let weight = |x, y| noise.map_or(1., |grid| grid.relative_precision(x, y));
    let mut labels = vec![usize::MAX; count];
    let mut nodes = Vec::new();
    // Collapse exact connected plateaus first. This cannot increase the
    // coding objective and avoids putting flat background pixels on the heap.
    let mut todo = Vec::new();
    for p in 0..count {
        if p % r.width == 0 {
            progress(p, 2 * count)?;
        }
        if labels[p] != usize::MAX {
            continue;
        }
        let id = nodes.len();
        let ink = &r.bgra[4 * p..4 * p + 4];
        let mut n = 0;
        let mut spatial = SpatialMoments::default();
        todo.push(p);
        labels[p] = id;
        while let Some(i) = todo.pop() {
            n += 1;
            let x = i % r.width;
            spatial.sample(x, i / r.width, weight(x, i / r.width));
            for j in [
                (x > 0).then(|| i - 1),
                (x + 1 < r.width).then_some(i + 1),
                (i >= r.width).then(|| i - r.width),
                (i + r.width < count).then_some(i + r.width),
            ]
            .into_iter()
            .flatten()
            {
                if labels[j] == usize::MAX && r.bgra[4 * j..4 * j + 4] == *ink {
                    labels[j] = id;
                    todo.push(j);
                }
            }
        }
        spatial.center();
        nodes.push(Node {
            spatial,
            n,
            sum: std::array::from_fn(|c| ink[c] as f64 * spatial.weight),
            ..Default::default()
        });
    }
    let connect = |nodes: &mut [Node], parent: &[usize]| {
        for p in 0..count {
            let a = parent[labels[p]];
            for q in [
                (p % r.width + 1 < r.width).then_some(p + 1),
                (p + r.width < count).then_some(p + r.width),
            ]
            .into_iter()
            .flatten()
            {
                let b = parent[labels[q]];
                if a != b {
                    nodes[a].neighbors.add(b, 1);
                    nodes[b].neighbors.add(a, 1);
                }
            }
        }
    };
    let mut parent: Vec<_> = (0..nodes.len()).collect();
    connect(&mut nodes, &parent);
    let mut prior = CodingCost {
        noise_variance,
        // A new connected paint needs a grid seed and BGRA. Shared boundaries
        // are already charged in gain(). A ramp adds an endpoint RGB and axis.
        region_bits: 32. + libm::log2((r.width + 1) as f64 * (r.height + 1) as f64),
        ramp_bits: 24. + libm::log2(2. * r.width as f64 * r.height as f64),
        resolved: false,
    };
    for node in &mut nodes {
        node.bits = node.spatial.bits(node.n, node.scatter, prior);
    }
    let mut merged = 0;
    let mut cleanup_live = nodes.len();
    loop {
        let mut queue = MergeQueue::new();
        let before = merged;
        for (a, n) in nodes.iter().enumerate() {
            n.neighbors.visit_from(a + 1, |b, len| enqueue(&nodes, &mut queue, a, b, len, prior));
        }
        while let Some(pair) = queue.pop(&parent) {
            let (mut a, mut b) = (pair.a as usize, pair.b as usize);
            if [nodes[a].revision, nodes[b].revision] != pair.rev.map(|r| r as usize) {
                // Changed endpoint statistics invalidate this score. Reprice
                // on demand, leaving unrelated boundaries at their old rank.
                if let Some(length) = nodes[a].neighbors.get(b) {
                    enqueue(&nodes, &mut queue, a, b, length, prior);
                }
                continue;
            }
            if nodes[a].neighbors.len() < nodes[b].neighbors.len() {
                std::mem::swap(&mut a, &mut b);
            }
            let (n, sum, scatter, spatial) = nodes[a].joint(&nodes[b]);
            nodes[a].spatial = spatial;
            nodes[a].bits = spatial.bits(n, scatter, prior);
            nodes[a].n = n;
            nodes[a].sum = sum;
            nodes[a].scatter = scatter;
            nodes[a].neighbors.remove(b);
            nodes[a].revision += 1;
            nodes[b].revision += 1;
            parent[b] = a;
            merged += 1;
            if merged % r.width == 0 {
                progress(count + merged, 2 * count)?;
            }
            std::mem::take(&mut nodes[b].neighbors).visit_from(0, |j, len| {
                if j != a {
                    nodes[j].neighbors.remove(b);
                    nodes[j].neighbors.add(a, len);
                    let length = nodes[a].neighbors.add(j, len);
                    enqueue(&nodes, &mut queue, a, j, length, prior);
                }
            });
            let live = nodes.len() - merged;
            if live <= cleanup_live / 2 {
                // Dead endpoints never acquire adjacency again. Live stale
                // events remain available for the original repricing.
                queue.retain_live(&parent);
                cleanup_live = live;
            }
        }
        if merged != before {
            continue;
        }
        for i in 0..parent.len() {
            let mut j = i;
            while parent[j] != j {
                parent[j] = parent[parent[j]];
                j = parent[j];
            }
            parent[i] = j;
        }
        if prior.resolved {
            break;
        }
        // A ramp grows through a stage where it spans two samples, so allow one
        // there. But two samples fit a ramp between any two colors. In a region
        // that never grew wider it can only be a hard step, for example a thin
        // line beside another paint. Return those samples and merge once more.
        prior.resolved = true;
        let mut step = vec![false; nodes.len()];
        for (i, node) in nodes.iter_mut().enumerate() {
            if parent[i] == i {
                let bits = node.spatial.bits(node.n, node.scatter, prior);
                step[i] = bits > node.bits;
                node.bits = bits;
            }
            node.neighbors = Neighbors::default();
        }
        if !step.contains(&true) {
            break;
        }
        let returned: Vec<bool> = parent.iter().map(|&root| step[root]).collect();
        for i in (0..nodes.len()).filter(|&i| returned[i]) {
            merged -= usize::from(parent[i] != i);
            parent[i] = i;
            nodes[i] = Node::default();
        }
        for (p, &i) in labels.iter().enumerate().filter(|&(_, &i)| returned[i]) {
            nodes[i].n += 1;
            let (x, y) = (p % r.width, p / r.width);
            nodes[i].spatial.sample(x, y, weight(x, y));
            nodes[i].sum = std::array::from_fn(|c| r.bgra[4 * p + c] as f64 * nodes[i].spatial.weight);
        }
        for i in (0..nodes.len()).filter(|&i| returned[i]) {
            nodes[i].spatial.center();
        }
        connect(&mut nodes, &parent);
        cleanup_live = nodes.len() - merged;
    }
    let mut next = 0;
    let mut ids = vec![-1; nodes.len()];
    Ok(labels
        .into_iter()
        .map(|i| {
            let k = parent[i];
            if ids[k] < 0 {
                ids[k] = next;
                next += 1;
            }
            ids[k]
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_pair_size_and_boundary_order() {
        assert_eq!(std::mem::size_of::<Pair>(), 24);
        let mut pairs = Vec::new();
        for gain in [0.125, 1., 1.0e12] {
            for a in [0, 1, i32::MAX as u32 - 1] {
                for b in [0, 1, i32::MAX as u32 - 1] {
                    for rev in [[0, 0], [1, 0], [0, 1], [i32::MAX as u32 - 1; 2]] {
                        pairs.push(Pair { gain, a, b, rev });
                    }
                }
            }
        }
        for left in &pairs {
            for right in &pairs {
                let expected = left.gain.total_cmp(&right.gain)
                    .then_with(|| (right.a as usize).cmp(&(left.a as usize)))
                    .then_with(|| (right.b as usize).cmp(&(left.b as usize)))
                    .then_with(|| left.rev.map(|v| v as usize).cmp(&right.rev.map(|v| v as usize)));
                assert_eq!(left.cmp(right), expected);
            }
        }
    }

    #[test]
    fn deferred_pairs_keep_exact_priority_when_gains_rise() {
        let mut queue = MergeQueue::new();
        let mut parent = [0, 1, 2, 3];
        let pair = |gain, b| Pair { gain, a: 0, b, rev: [0; 2] };
        queue.push(pair(1., 1));
        queue.push(pair(2., 2));
        queue.push(pair(2., 1));
        queue.push(pair(0.5, 3));
        assert!(queue.pop(&parent) == Some(pair(2., 1)));

        // A merge can add both a higher gain and a closer competitor in
        // the current range. The lower pending pair with endpoint 1 dies.
        parent[1] = 0;
        queue.push(pair(2.0_f64.next_up(), 3));
        queue.push(pair(200., 2));
        assert!(queue.pop(&parent) == Some(pair(200., 2)));
        assert!(queue.pop(&parent) == Some(pair(2.0_f64.next_up(), 3)));
        assert!(queue.pop(&parent) == Some(pair(2., 2)));
        assert!(queue.pop(&parent) == Some(pair(0.5, 3)));
        assert!(queue.pop(&parent).is_none());
    }

    #[test]
    fn inline_neighbors_match_the_ordered_tree() {
        let mut neighbors = Neighbors::default();
        let mut reference = BTreeMap::<usize, u32>::new();
        let mut seed = 59_u64;
        for i in 0..1800 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let id = match i % 19 {
                0 if i >= 80 => i32::MAX as usize - 1,
                _ if i < 80 => (seed >> 32) as usize % 4,
                _ => (seed >> 32) as usize % 65,
            };
            if i % 5 == 0 {
                neighbors.remove(id);
                reference.remove(&id);
            } else {
                let length = 1 + (seed >> 55) as u32;
                let expected = reference.entry(id).or_default();
                *expected += length;
                assert_eq!(neighbors.add(id, length), *expected);
            }
            assert_eq!(neighbors.len(), reference.len());
            assert_eq!(neighbors.get(id), reference.get(&id).copied());
            let lower = i % 47;
            let mut observed = Vec::new();
            neighbors.visit_from(lower, |key, len| observed.push((key, len)));
            assert_eq!(observed, reference.range(lower..).map(|(&key, &len)| (key, len)).collect::<Vec<_>>());
        }
        let mut fresh = Neighbors::default();
        for id in (0..5).rev() {
            fresh.add(id, 1);
        }
        for id in 0..5 {
            fresh.remove(id);
        }
        assert_eq!(fresh.len(), 0);
        assert_eq!(fresh.add(2, u32::MAX - 2), u32::MAX - 2);
        assert_eq!(fresh.add(2, 1), u32::MAX - 1);
    }

    fn compare_partition(raster: Raster<'_>) {
        let started = std::time::Instant::now();
        let expected = frozen_oracle::partition(raster, &mut |_, _| Ok(())).unwrap();
        let baseline_seconds = started.elapsed().as_secs_f64();
        let started = std::time::Instant::now();
        let actual = partition(raster, &mut |_, _| Ok(())).unwrap();
        let candidate_seconds = started.elapsed().as_secs_f64();
        assert_eq!(actual, expected);
        eprintln!("partition-oracle width={} height={} baseline_seconds={baseline_seconds:.6} candidate_seconds={candidate_seconds:.6} equal=true",raster.width,raster.height);
    }

    #[test]
    fn combined_heap_matches_frozen_procedural_partitions() {
        for (width, height) in [(1, 1), (1, 129), (129, 1), (37, 29), (128, 128)] {
            for kind in 0..5 {
                let mut seed = 41_u64;
                let mut pixels = Vec::new();
                for y in 0..height {
                    for x in 0..width {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                        let value = match kind {
                            0 => 90,
                            1 => ((x + y) % 2 * 255) as u8,
                            2 => ((x / 7 + y / 11) % 4 * 60) as u8,
                            3 => ((x + y) % 256) as u8,
                            _ => (seed >> 32) as u8,
                        };
                        let alpha = if kind == 4 { (seed >> 40) as u8 } else { 255 };
                        pixels.extend_from_slice(&[value.min(alpha), value.min(alpha), value.min(alpha), alpha]);
                    }
                }
                compare_partition(Raster { width, height, bgra: &pixels });
            }
        }
    }

    #[test]
    #[ignore = "requires the fixed development image bundle"]
    fn combined_heap_matches_frozen_development_partitions() {
        use sha2::{Digest, Sha256};
        let root = std::path::PathBuf::from(std::env::var("OPENVECTOR_DEV_LARGE").unwrap());
        let manifest: serde_json::Value = serde_json::from_slice(&std::fs::read(root.join("manifest.json")).unwrap()).unwrap();
        for id in ["photo-utah-dunes", "line-flammarion"] {
            let item = manifest.as_array().unwrap().iter().find(|m| m["id"] == id).unwrap();
            let encoded = std::fs::read(root.join(item["file"].as_str().unwrap())).unwrap();
            assert_eq!(format!("{:x}", Sha256::digest(&encoded)), item["sha256"].as_str().unwrap());
            let decoded = crate::image_input::decode_image(&encoded).unwrap();
            let image = crate::image_pipeline::prepare_original_image(decoded.width, decoded.height, &decoded.bgra, decoded.has_alpha).unwrap();
            eprintln!("partition-oracle case={id} pixels=original");
            compare_partition(Raster { width:image.width, height:image.height, bgra:&image.bgra });
            if let Some(span) = decoded.jpeg_block_span {
                if let Some(pixels) = crate::jpeg_partition::local_partition_pixels(image.width, image.height, &image.bgra, span) {
                    eprintln!("partition-oracle case={id} pixels=jpeg-proposal");
                    compare_partition(Raster { width:image.width, height:image.height, bgra:&pixels });
                }
            }
        }
    }

    #[test]
    fn two_thin_strokes_side_by_side_are_not_one_ramp() {
        let (width, height) = (24, 24);
        let bgra: Vec<u8> = (0..width * height)
            .flat_map(|i| {
                let v = match (i % width, (8..14).contains(&(i / width))) {
                    (11, true) => 40,
                    (12, true) => 220,
                    _ => 130,
                };
                [v, v, v, 255]
            })
            .collect();
        let labels = partition(Raster { width, height, bgra: &bgra }, &mut |_, _| Ok(())).unwrap();
        let row = &labels[10 * width..][..width];
        assert!(row[11] != row[12] && row[11] != row[0] && row[12] != row[0], "{row:?}");
    }

    #[test]
    fn a_soft_ramp_still_grows_through_two_samples() {
        let bgra: Vec<u8> = (0..32 * 32).flat_map(|i| [60 + 4 * (i % 32) as u8; 3].into_iter().chain([255])).collect();
        let labels = partition(Raster { width: 32, height: 32, bgra: &bgra }, &mut |_, _| Ok(())).unwrap();
        assert!(labels.iter().all(|&label| label == 0));
    }

    #[test]
    fn grayscale_ramp_merges_consistently_across_targets() {
        let gray = [
            75, 147, 248, 220, 65, 61, 126, 163, 160, 162, 162, 162, 158, 66,
            76, 180, 248, 175, 62, 62, 131, 160, 163, 164, 163, 161, 154, 65,
            104, 210, 246, 129, 59, 62, 154, 157, 161, 163, 161, 158, 153, 64,
        ];
        let bgra: Vec<u8> = gray.into_iter().flat_map(|v| [v, v, v, 255]).collect();
        let raster = Raster { width: 14, height: 3, bgra: &bgra };
        let labels = partition(raster, &mut |_, _| Ok(())).unwrap();
        let expected = [
            0, 1, 2, 3, 4, 4, 5, 6, 6, 6, 6, 6, 6, 7,
            0, 1, 2, 3, 4, 4, 5, 6, 6, 6, 6, 6, 6, 7,
            8, 1, 2, 3, 4, 4, 6, 6, 6, 6, 6, 6, 6, 7,
        ];
        assert_eq!(labels, expected);
    }
}
