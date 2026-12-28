//! Connected region merging with a paint and contour description cost.
use crate::region_data::Raster;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap};
type Channels = [f64; 4];
#[derive(Clone, Copy)]
struct CodingCost {
    noise_variance: f64,
    region_bits: f64,
    ramp_bits: f64,
    resolved: bool,
}
fn energy(p: Channels) -> f64 {
    (0..3).map(|i| p[i] * p[i] + (p[i] - p[3]).powi(2)).sum()
}
#[derive(Clone, Copy, Default)]
struct SpatialMoments {
    position: [f64; 2],
    covariance: [f64; 3],
    paint: [[f64; 3]; 2],
}
impl SpatialMoments {
    fn sample(&mut self, x: usize, y: usize) {
        let (x, y) = (x as f64, y as f64);
        self.position[0] += x;
        self.position[1] += y;
        self.covariance[0] += x * x;
        self.covariance[1] += x * y;
        self.covariance[2] += y * y;
    }
    fn center(&mut self, n: usize) {
        for (j, (a, b)) in [(0, 0), (0, 1), (1, 1)].into_iter().enumerate() {
            self.covariance[j] -= self.position[a] * self.position[b] / n as f64;
        }
    }
    fn joined(a: &Node, b: &Node, weight: f64, paint: Channels) -> Self {
        let dxy: [f64; 2] = std::array::from_fn(|i| {
            a.spatial.position[i] / a.n as f64 - b.spatial.position[i] / b.n as f64
        });
        Self {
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
        let two_samples = 0.25 * n as f64 * (1. + 1e-9);
        if prior.resolved && a <= two_samples {
            return flat;
        }
        let x = u.map(|v| v / a.sqrt());
        let y = if determinant > a * b * f64::EPSILON && !(prior.resolved && determinant / a <= two_samples) {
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

#[derive(Default, Clone)]
struct Node {
    spatial: SpatialMoments,
    n: usize,
    sum: Channels,
    scatter: f64,
    neighbors: BTreeMap<usize, usize>,
    revision: usize,
    bits: f64,
}
impl Node {
    fn loss(n: usize, s: f64, variance: f64) -> f64 {
        let n = n as f64;
        3. * n * (1. + s / (6. * n * variance)).log2()
    }
    fn joint(&self, b: &Self) -> (usize, Channels, f64, SpatialMoments) {
        let n = self.n + b.n;
        let delta = std::array::from_fn(|i| self.sum[i] / self.n as f64 - b.sum[i] / b.n as f64);
        let weight = self.n as f64 * b.n as f64 / n as f64;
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
    a: usize,
    b: usize,
    rev: [usize; 2],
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
fn enqueue(
    nodes: &[Node],
    heap: &mut BinaryHeap<Pair>,
    a: usize,
    b: usize,
    length: usize,
    prior: CodingCost,
) {
    let (a, b) = (a.min(b), a.max(b));
    let gain = nodes[a].gain(&nodes[b], length, prior);
    if gain > 0. {
        heap.push(Pair {
            gain,
            a,
            b,
            rev: [nodes[a].revision, nodes[b].revision],
        });
    }
}
pub(super) fn partition(
    r: Raster<'_>,
    progress: &mut impl FnMut(usize, usize) -> Result<(), String>,
) -> Result<Vec<i32>, String> {
    let count = r.width * r.height;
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
            spatial.sample(x, i / r.width);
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
        spatial.center(n);
        nodes.push(Node {
            spatial,
            n,
            sum: std::array::from_fn(|c| ink[c] as f64 * n as f64),
            ..Default::default()
        });
    }
    for p in 0..count {
        let a = labels[p];
        for q in [
            (p % r.width + 1 < r.width).then_some(p + 1),
            (p + r.width < count).then_some(p + r.width),
        ]
        .into_iter()
        .flatten()
        {
            let b = labels[q];
            if a != b {
                *nodes[a].neighbors.entry(b).or_default() += 1;
                *nodes[b].neighbors.entry(a).or_default() += 1;
            }
        }
    }
    let mut parent: Vec<_> = (0..nodes.len()).collect();
    let mut heap = BinaryHeap::new();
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
    let variance = if details.is_empty() {
        1. / 12.
    } else {
        *details.select_nth_unstable_by(mid, f64::total_cmp).1 + 1. / 12.
    };
    // A separately editable closed contour needs a paint and at least three
    // vertices, each with two coordinates stored to a hundredth of a pixel.
    drop(details);
    let mut prior = CodingCost {
        noise_variance: variance,
        // A new connected paint needs a grid seed and BGRA. Shared boundaries
        // are already charged in gain(). A ramp adds an endpoint RGB and axis.
        region_bits: 32. + ((r.width + 1) as f64 * (r.height + 1) as f64).log2(),
        ramp_bits: 24. + (2. * r.width as f64 * r.height as f64).log2(),
        resolved: false,
    };
    for node in &mut nodes {
        node.bits = node.spatial.bits(node.n, node.scatter, prior);
    }
    let plateaus = nodes.clone();
    let mut merged = 0;
    loop {
        for (a, n) in nodes.iter().enumerate() {
            for (&b, &len) in n.neighbors.range(a + 1..) {
                enqueue(&nodes, &mut heap, a, b, len, prior);
            }
        }
        if heap.is_empty() && prior.resolved {
            break;
        }
        while let Some(pair) = heap.pop() {
            let (mut a, mut b) = (pair.a, pair.b);
            if [nodes[a].revision, nodes[b].revision] != pair.rev {
                // Changed endpoint statistics invalidate this score. Reprice
                // on demand, leaving unrelated boundaries at their old rank.
                if let Some(&length) = nodes[a].neighbors.get(&b) {
                    enqueue(&nodes, &mut heap, a, b, length, prior);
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
            nodes[a].neighbors.remove(&b);
            nodes[a].revision += 1;
            nodes[b].revision += 1;
            parent[b] = a;
            merged += 1;
            if merged % r.width == 0 {
                progress(count + merged, 2 * count)?;
            }
            for (j, len) in std::mem::take(&mut nodes[b].neighbors) {
                if j == a {
                    continue;
                }
                nodes[j].neighbors.remove(&b);
                *nodes[j].neighbors.entry(a).or_default() += len;
                let length = nodes[a].neighbors.entry(j).or_default();
                *length += len;
                let length = *length;
                enqueue(&nodes, &mut heap, a, j, length, prior);
            }
        }
        // The merge above has settled. A region that still needs a ramp across two
        // samples goes back to its plateaus, then merging resumes without such ramps.
        if !prior.resolved {
            for i in 0..parent.len() {
                while parent[parent[i]] != parent[i] {
                    parent[i] = parent[parent[i]];
                }
            }
            prior.resolved = true;
            let roots = parent.clone();
            for (i, &root) in roots.iter().enumerate() {
                if i == root {
                    let bits = nodes[i].spatial.bits(nodes[i].n, nodes[i].scatter, prior);
                    if bits > nodes[i].bits {
                        for j in (0..roots.len()).filter(|&j| roots[j] == root) {
                            parent[j] = j;
                            nodes[j] = plateaus[j].clone();
                        }
                    } else {
                        nodes[i].bits = bits;
                    }
                }
            }
            for node in &mut nodes {
                node.neighbors.clear();
            }
            for p in 0..count {
                for q in [(p % r.width + 1 < r.width).then_some(p + 1), (p + r.width < count).then_some(p + r.width)]
                    .into_iter()
                    .flatten()
                {
                    let (a, b) = (parent[labels[p]], parent[labels[q]]);
                    if a != b {
                        *nodes[a].neighbors.entry(b).or_default() += 1;
                        *nodes[b].neighbors.entry(a).or_default() += 1;
                    }
                }
            }
        }
    }
    for i in 0..parent.len() {
        let mut j = i;
        while parent[j] != j {
            parent[j] = parent[parent[j]];
            j = parent[j];
        }
        parent[i] = j;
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
