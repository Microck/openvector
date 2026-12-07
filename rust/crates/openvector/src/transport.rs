use crate::contours::Geometry;
use crate::image_measurement_kernel::KernelRegion;

type Point = [f64; 2];
#[derive(Clone, Debug)]
struct Boundary {
    nodes: [usize; 2],
    origin: [Point; 2],
    regions: [Option<usize>; 2],
    contrast: [f64; 4],
}
#[derive(Clone, Debug, Default)]
pub(crate) struct Transport {
    faces: Vec<Face>,
    edges: Vec<Boundary>,
    reference: Vec<[f64; 4]>,
    change: Vec<[f64; 4]>,
    slots: Vec<usize>,
    boundary_reference: Vec<[f64; 4]>,
    base_energy: f64,
}
fn inner(a: [f64; 4], b: [f64; 4]) -> f64 {
    (0..3)
        .map(|c| a[c] * b[c] + (a[c] - a[3]) * (b[c] - b[3]))
        .sum::<f64>()
        * 0.5
}
fn clip_axis(a: f64, d: f64, lo: f64, hi: f64, t: &mut Point) -> bool {
    if d == 0. {
        return a >= lo && a <= hi;
    }
    let v = (lo - a) / d;
    let w = (hi - a) / d;
    t[0] = t[0].max(v.min(w));
    t[1] = t[1].min(v.max(w));
    t[0] < t[1]
}
// Integral of clamp(x-column,0,1) dy in one pixel row.
fn edge_area(a: Point, b: Point, col: f64, row: f64) -> f64 {
    let dy = b[1] - a[1];
    if dy == 0. {
        return 0.;
    }
    let mut t = [0., 1.];
    if !clip_axis(a[1], dy, row, row + 1., &mut t) {
        return 0.;
    }
    let dx = b[0] - a[0];
    let x = a[0] + t[0] * dx - col;
    let y = a[0] + t[1] * dx - col;
    let (lo, hi) = (x.min(y), x.max(y));
    let delta = dy * (t[1] - t[0]);
    if hi <= 0. {
        return 0.;
    }
    if lo >= 1. {
        return delta;
    }
    if lo >= 0. && hi <= 1. {
        return delta * ((lo + hi) * 0.5);
    }
    let u = lo.max(0.);
    let v = hi.min(1.);
    delta * ((v - u) * (u + v) * 0.5 + (hi - 1.).max(0.)) / (hi - lo)
}
#[derive(Clone, Debug)]
struct Face {
    jump: [f64; 4],
    edge: usize,
    times: Point,
    cells: [Option<usize>; 2],
    normal: Point,
    derivative: [[Point; 2]; 2],
}
fn sub(a: Point, b: Point) -> Point {
    [a[0] - b[0], a[1] - b[1]]
}
fn dot(a: Point, b: Point) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}
fn lerp(a: Point, b: Point, t: f64) -> Point {
    [a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])]
}
impl Transport {
    pub(crate) fn prepare(
        w: usize,
        h: usize,
        geo: &Geometry,
        labels: &[i64],
        rgba: &[u8],
        regions: &[KernelRegion],
    ) -> Self {
        let mut s = Self::default();
        let mut seen = std::collections::BTreeSet::new();
        let mut prefix = vec![[0.; 4]; (w + 1) * h];
        s.reference.resize(w * h, [0.; 4]);
        for (i, r) in geo.regions.iter().enumerate() {
            for k in 0..r.contour.len() {
                let u = r.contour[k];
                let v = r.contour[(k + 1) % r.contour.len()];
                if !seen.insert((u.min(v), u.max(v))) {
                    continue;
                }
                let j = r.boundary[k][1];
                let other = if j < 0 {
                    [0.; 4]
                } else {
                    regions[j as usize].color
                };
                let jump: [f64; 4] =
                    std::array::from_fn(|c| f64::from(regions[i].color[c]) - f64::from(other[c]));
                let a = [geo.nodes[u].x, geo.nodes[u].y];
                let b = [geo.nodes[v].x, geo.nodes[v].y];
                let dy = b[1] - a[1];
                let x0 = (a[0].min(b[0]).floor() as usize).min(w);
                let x1 = (a[0].max(b[0]).ceil() as usize).min(w);
                for y in a[1].min(b[1]).floor() as usize..(a[1].max(b[1]).ceil() as usize).min(h) {
                    let mut t = [0., 1.];
                    if !clip_axis(a[1], dy, y as f64, y as f64 + 1., &mut t) {
                        continue;
                    }
                    let full = (t[1] - t[0]) * dy;
                    for ch in 0..4 {
                        prefix[y * (w + 1)][ch] += full * jump[ch];
                        prefix[y * (w + 1) + x0][ch] -= full * jump[ch];
                    }
                    for x in x0..x1 {
                        let area = edge_area(a, b, x as f64, y as f64);
                        for ch in 0..4 {
                            s.reference[y * w + x][ch] += area * jump[ch];
                        }
                    }
                }
                s.edges.push(Boundary {
                    nodes: [u, v],
                    origin: [a, b],
                    regions: [Some(i), usize::try_from(j).ok()],
                    contrast: jump,
                });
            }
        }
        for y in 0..h {
            let mut active = [0.; 4];
            for x in 0..w {
                let p = y * w + x;
                for c in 0..4 {
                    active[c] += prefix[y * (w + 1) + x][c];
                    s.reference[p][c] += active[c] - f64::from(rgba[4 * p + c]) / 255.;
                }
                s.base_energy += 0.5 * inner(s.reference[p], s.reference[p]);
            }
        }
        for (edge, e) in s.edges.iter().enumerate() {
            let [a, b] = e.origin;
            let mut cuts = vec![0., 1.];
            for (k, limit) in [w, h].into_iter().enumerate() {
                let left = a[k].min(b[k]).ceil().max(0.) as usize;
                let right = (a[k].max(b[k]).floor() as usize).min(limit);
                for i in left..=right {
                    let t = (i as f64 - a[k]) / (b[k] - a[k]);
                    if t > 0. && t < 1. {
                        cuts.push(t);
                    }
                }
            }
            cuts.sort_by(f64::total_cmp);
            cuts.dedup();
            for interval in cuts.windows(2) {
                let times = [interval[0], interval[1]];
                let mid = lerp(a, b, (times[0] + times[1]) * 0.5);
                let length = times[1] - times[0];
                let normal = [(b[1] - a[1]) * length, (a[0] - b[0]) * length];
                // An interior fragment paints only its containing pixel. On a
                // lattice line, signed motion deposits into distinct neighbours.
                let cell = |side: f64| -> Option<usize> {
                    let index = |k: usize| {
                        let v = mid[k];
                        let mut i = v.floor() as i64;
                        if v == i as f64 && side * normal[k] < 0. {
                            i -= 1;
                        }
                        i
                    };
                    let (x, y) = (index(0), index(1));
                    if x >= 0 && y >= 0 && x < w as i64 && y < h as i64 {
                        Some(y as usize * w + x as usize)
                    } else {
                        None
                    }
                };
                s.faces.push(Face {
                    jump: e.contrast,
                    edge,
                    times,
                    cells: [cell(-1.), cell(1.)],
                    normal,
                    derivative: [[[0.; 2]; 2]; 2],
                });
            }
        }
        let mut incident = vec![false; w * h];
        for f in &s.faces {
            for i in f.cells.into_iter().flatten() {
                incident[i] = true;
            }
        }
        let correction = |id: Option<usize>, p: usize| -> [f64; 4] {
            let Some(id) = id else {
                return [0.; 4];
            };
            let prior = regions[id].color.map(f64::from);
            let mut diff = [0.; 4];
            let mut n = 1.;
            let (x, y) = (p % w, p / w);
            for yy in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                for xx in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                    let j = yy * w + xx;
                    if incident[j] || labels[j] != id as i64 {
                        continue;
                    }
                    for c in 0..4 {
                        diff[c] += f64::from(rgba[4 * j + c]) / 255. - prior[c];
                    }
                    n += 1.;
                }
            }
            diff.map(|v| v / n)
        };
        s.base_energy = 0.;
        for (i, r) in s.reference.iter_mut().enumerate() {
            if incident[i] {
                let bias = correction(Some(labels[i] as usize), i);
                for c in 0..4 {
                    r[c] += bias[c];
                }
            }
            s.base_energy += 0.5 * inner(*r, *r);
        }
        for f in &mut s.faces {
            let e = &s.edges[f.edge];
            let updates = std::array::from_fn::<_, 2, _>(|k| {
                f.cells[k].map_or([0.; 4], |i| correction(e.regions[k], i))
            });
            for c in 0..4 {
                f.jump[c] += updates[0][c] - updates[1][c];
            }
        }
        // Faces and their raster cells do not change during a line search. Number
        // cells by first visit so the energy reduction keeps its original order.
        s.slots = vec![usize::MAX; w * h];
        for face in &mut s.faces {
            for cell in face.cells.iter_mut().flatten() {
                let pixel = *cell;
                if s.slots[pixel] == usize::MAX {
                    s.slots[pixel] = s.boundary_reference.len();
                    s.boundary_reference.push(s.reference[pixel]);
                }
                *cell = s.slots[pixel];
            }
        }
        s.change.resize(s.boundary_reference.len(), [0.; 4]);
        s
    }
    pub(crate) fn energy(&mut self, xy: &[f64]) -> f64 {
        self.evaluate::<true>(xy)
    }

    pub(crate) fn evaluate<const CACHE_DERIVATIVES: bool>(&mut self, xy: &[f64]) -> f64 {
        self.change.fill([0.; 4]);
        for face in &mut self.faces {
            let e = &self.edges[face.edge];
            let ds: [Point; 2] = std::array::from_fn(|i| {
                let n = e.nodes[i];
                sub([xy[2 * n], xy[2 * n + 1]], e.origin[i])
            });
            let [u, v] = face.times.map(|t| lerp(ds[0], ds[1], t));
            let (a, b) = (dot(face.normal, u), dot(face.normal, v));
            let rotation = (u[0] * v[1] - u[1] * v[0]) * 0.5;
            let (lo, hi) = if a == 0. && b == 0. {
                (0., 0.5)
            } else if a >= 0. && b >= 0. {
                (0., 1.)
            } else if a <= 0. && b <= 0. {
                (0., 0.)
            } else if a > b {
                (0., a / (a - b))
            } else {
                (a / (a - b), 1.)
            };
            let span = hi - lo;
            let m = (hi + lo) * 0.5;
            let mut weight = if a == 0. && b == 0. {
                [0.25, 0.25]
            } else {
                [span * (1. - m), span * m]
            };
            let pos = weight[0] * a + weight[1] * b + span * rotation;
            if CACHE_DERIVATIVES && a * b < 0. {
                let q = rotation * (if a > b { 1. } else { -1. }) / (a - b).powi(2);
                weight[0] -= q * b;
                weight[1] += q * a;
            }
            let shear = [[0.5 * v[1], -0.5 * v[0]], [-0.5 * u[1], 0.5 * u[0]]];
            for (side, area) in [0.5 * (a + b) + rotation - pos, pos]
                .into_iter()
                .enumerate()
            {
                if let Some(px) = face.cells[side] {
                    for c in 0..4 {
                        self.change[px][c] += area * face.jump[c];
                    }
                }
                if !CACHE_DERIVATIVES {
                    continue;
                }
                for k in 0..2 {
                    let grad: Point = std::array::from_fn(|i| {
                        let positive = weight[i] * face.normal[k] + span * shear[i][k];
                        if side == 1 {
                            positive
                        } else {
                            0.5 * face.normal[k] + shear[i][k] - positive
                        }
                    });
                    face.derivative[side][0][k] =
                        (1. - face.times[0]) * grad[0] + (1. - face.times[1]) * grad[1];
                    face.derivative[side][1][k] = face.times[0] * grad[0] + face.times[1] * grad[1];
                }
            }
        }
        self.base_energy
            + self
                .boundary_reference
                .iter()
                .zip(&self.change)
                .map(|(&r, &v)| inner(r, v) + 0.5 * inner(v, v))
                .sum::<f64>()
    }
    pub(crate) fn reference_residual(&self, pixel: usize) -> [f64; 4] {
        self.reference[pixel]
    }
    pub(crate) fn motion(&self, pixel: usize) -> [f64; 4] {
        self.change
            .get(self.slots[pixel])
            .copied()
            .unwrap_or([0.; 4])
    }
    pub(crate) fn gradient(&self, d: &mut [f64]) {
        for face in &self.faces {
            let e = &self.edges[face.edge];
            for (i, p) in face.cells.iter().enumerate() {
                if let Some(p) = p {
                    let r = std::array::from_fn(|k| {
                        self.boundary_reference[*p][k] + self.change[*p][k]
                    });
                    let v = inner(r, face.jump);
                    for (n, g) in e.nodes.into_iter().zip(face.derivative[i]) {
                        d[2 * n] += v * g[0];
                        d[2 * n + 1] += v * g[1];
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_coverage_integral_reverses_sign_and_clips_at_cell_edges() {
        let a = [-1., 0.];
        let b = [2., 1.];
        assert_eq!(edge_area(a, b, 0., 0.), 0.5);
        assert_eq!(edge_area(b, a, 0., 0.), -0.5);
        assert_eq!(edge_area(a, b, 0., 1.), 0.);
    }

    #[test]
    fn a_packed_cell_receives_the_flux_of_a_translating_boundary() {
        let mut t = Transport::default();
        t.edges.push(Boundary {
            nodes: [0, 1],
            origin: [[0., 0.], [0., 1.]],
            regions: [None, None],
            contrast: [1.; 4],
        });
        t.faces.push(Face {
            edge: 0,
            times: [0., 1.],
            cells: [None, Some(0)],
            normal: [1., 0.],
            jump: [1.; 4],
            derivative: [[[0.; 2]; 2]; 2],
        });
        t.slots = vec![usize::MAX, 0];
        t.boundary_reference.push([0.; 4]);
        t.change.push([0.; 4]);
        let xy = [0.25, 0., 0.25, 1.];
        let energy = t.energy(&xy);
        for probe in [[0., 0., 0., 1.], [-0.25, 0.125, 0.5, 1.], xy] {
            assert_eq!(t.evaluate::<false>(&probe).to_bits(), t.energy(&probe).to_bits());
        }
        assert_eq!(t.motion(0), [0.; 4]);
        assert_eq!(t.motion(1), [0.25; 4]);
        let mut gradient = [0.; 4];
        t.gradient(&mut gradient);
        let h = 1. / 1024.;
        let after = t.energy(&[xy[0] + h, 0., xy[2] + h, 1.]);
        let before = t.energy(&[xy[0] - h, 0., xy[2] - h, 1.]);
        assert!(((after - before) / (2. * h) - gradient[0] - gradient[2]).abs() < 1e-10);
        assert_eq!(energy, t.energy(&xy));
    }
}
