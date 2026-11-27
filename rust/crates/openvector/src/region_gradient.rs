//! Two-stop paints for opaque interiors of basic document traces.
use crate::{contour_fitting::FittedGeometry, image_resize::OwnedImage};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GradientGeometry {
    Linear { ends: [[f64; 2]; 2] },
    Radial { center: [f64; 2], radii: [f64; 2] },
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RegionPaint {
    pub geometry: GradientGeometry,
    pub colors: [[u8; 3]; 2],
}
pub type RegionPaints = BTreeMap<usize, RegionPaint>;
impl RegionPaint {
    pub(crate) fn definition(&self, id: usize) -> String {
        let (tag, coordinates, offset) = match self.geometry {
            GradientGeometry::Linear {
                ends: [[x, y], [u, v]],
            } => (
                "linearGradient",
                format!(
                    r#"x1="{:.2}" y1="{:.2}" x2="{:.2}" y2="{:.2}""#,
                    100. * x,
                    100. * y,
                    100. * u,
                    100. * v
                ),
                String::new(),
            ),
            GradientGeometry::Radial {
                center: [x, y],
                radii: [inner, outer],
            } => (
                "radialGradient",
                format!(
                    r#"cx="{:.2}" cy="{:.2}" r="{:.2}""#,
                    100. * x,
                    100. * y,
                    100. * outer
                ),
                format!(r#" offset="{:.7}""#, inner / outer),
            ),
        };
        let hex = |[r, g, b]: [u8; 3]| format!("#{r:02x}{g:02x}{b:02x}");
        format!(
            r#"<{tag} id="p{id}" gradientUnits="userSpaceOnUse" {coordinates}><stop{offset} stop-color="{}"/><stop offset="1" stop-color="{}"/></{tag}>"#,
            hex(self.colors[0]),
            hex(self.colors[1])
        )
    }

    fn svg_cost(&self, id: usize) -> usize {
        self.definition(id).len() + format!(r#" fill="url(#p{id})""#).len() + "<defs></defs>".len()
    }

    fn rgb_at(&self, [x, y]: [f64; 2]) -> Rgb {
        let t = match self.geometry {
            GradientGeometry::Linear {
                ends: [[a, b], [u, v]],
            } => ((x - a) * (u - a) + (y - b) * (v - b)) / ((u - a).powi(2) + (v - b).powi(2)),
            GradientGeometry::Radial {
                center: [a, b],
                radii: [inner, outer],
            } => ((x - a).hypot(y - b) - inner) / (outer - inner),
        }
        .clamp(0., 1.);
        std::array::from_fn(|k| {
            (1. - t) * f64::from(self.colors[0][k]) + t * f64::from(self.colors[1][k])
        })
    }
}

type Rgb = [f64; 3];
// sRGB to D65 Lab. Admission compares the flat and proposed paints in ΔE00.
fn lab(c: Rgb) -> Rgb {
    let [r, g, b] = c.map(|v| {
        let s = v / 255.;
        if s > 0.04045 {
            ((s + 0.055) / 1.055).powf(2.4)
        } else {
            s / 12.92
        }
    });
    let [x, y, z] = [
        (0.412453 * r + 0.357580 * g + 0.180423 * b) / 0.95047,
        0.212671 * r + 0.715160 * g + 0.072169 * b,
        (0.019334 * r + 0.119193 * g + 0.950227 * b) / 1.08883,
    ]
    .map(|t| {
        if t > 0.008856 {
            t.cbrt()
        } else {
            7.787 * t + 16. / 116.
        }
    });
    [116. * y - 16., 500. * (x - y), 200. * (y - z)]
}
fn delta_e([l, a, b]: Rgb, [m, c, d]: Rgb) -> f64 {
    let corr = |v: f64| {
        let z = (v / 25.).powi(7);
        (z / (1. + z)).sqrt()
    };
    let g = 1.5 - 0.5 * corr((a.hypot(b) + c.hypot(d)) / 2.);
    let (a, c) = (a * g, c * g);
    let (u, v) = (a.hypot(b), c.hypot(d));
    let (h, j) = (
        b.atan2(a).to_degrees().rem_euclid(360.),
        d.atan2(c).to_degrees().rem_euclid(360.),
    );
    let dh = if u * v == 0. {
        0.
    } else {
        (j - h + 180.).rem_euclid(360.) - 180.
    };
    let hh = if u * v == 0. {
        h + j
    } else {
        (h + dh / 2.).rem_euclid(360.)
    };
    let co = |x: f64| x.to_radians().cos();
    let t = 1. - 0.17 * co(hh - 30.) + 0.24 * co(2. * hh) + 0.32 * co(3. * hh + 6.)
        - 0.20 * co(4. * hh - 63.);
    let ll = ((l + m) / 2. - 50.).powi(2);
    let cc = (u + v) / 2.;
    let dl = (m - l) / (1. + 0.015 * ll / (20. + ll).sqrt());
    let dc = (v - u) / (1. + 0.045 * cc);
    let hd = 2. * (u * v).sqrt() * (dh.to_radians() / 2.).sin() / (1. + 0.015 * cc * t);
    let rt = -2.
        * corr(cc)
        * (60. * (-((hh - 275.) / 25.).powi(2)).exp())
            .to_radians()
            .sin();
    (dl * dl + dc * dc + hd * hd + rt * dc * hd).max(0.).sqrt()
}

#[derive(Default, Clone)]
struct SpatialSamples {
    count: usize,
    train: Vec<usize>,
    check: Vec<usize>,
}
impl SpatialSamples {
    fn add(&mut self, index: usize, x: usize, y: usize) {
        self.count += 1;
        match (x / 8 + 3 * (y / 8)) % 4 {
            0 | 1 => self.train.push(index),
            2 => self.check.push(index),
            _ => {}
        }
    }
}

pub(crate) fn fit(im: &OwnedImage, seg: &[i32], g: &FittedGeometry) -> RegionPaints {
    let (w, h) = (im.width, im.height);
    let mut samples = vec![SpatialSamples::default(); g.regions.len()];
    for (i, &region) in seg.iter().enumerate() {
        let r = region as usize;
        if im.bgra[4 * i + 3] != 255 || g.regions[r].bgra[3] != 255 {
            continue;
        }
        let (x, y) = (i % w, i / w);
        // Boundary samples mix adjacent paints, so they must not determine either ramp.
        if (y.saturating_sub(1)..=(y + 1).min(h - 1))
            .all(|j| (x.saturating_sub(1)..=(x + 1).min(w - 1)).all(|k| seg[j * w + k] == region))
        {
            samples[r].add(i, x, y)
        }
    }
    samples
        .iter()
        .enumerate()
        .filter_map(|(r, s)| {
            let [b, g, rgb_r, _] = g.regions[r].bgra;
            fit_region(im, s, [rgb_r, g, b].map(f64::from), r).map(|paint| (r, paint))
        })
        .collect()
}

fn fit_region(
    im: &OwnedImage,
    samples: &SpatialSamples,
    flat: Rgb,
    id: usize,
) -> Option<RegionPaint> {
    let (train, check) = (&samples.train, &samples.check);
    let w = im.width;
    if train.len() < 4 || check.is_empty() {
        return None;
    }
    let rgb = |i: usize| [2, 1, 0].map(|k| im.bgra[4 * i + k] as f64);
    let xy = |i: usize| [(i % w) as f64 + 0.5, (i / w) as f64 + 0.5];
    let linear = fit_linear(samples, &xy, &rgb, flat, id);
    let Some(radial) = fit_radial(train, &xy, &rgb) else {
        return linear;
    };
    let cost = radial.svg_cost(id);
    let flat_lab = lab(flat);
    let gain = check
        .iter()
        .map(|&i| {
            let truth = lab(rgb(i));
            let point = xy(i);
            let prior = linear.as_ref().map_or(flat_lab, |p| lab(p.rgb_at(point)));
            delta_e(truth, prior) - delta_e(truth, lab(radial.rgb_at(point)))
        })
        .sum::<f64>();
    if gain * samples.count as f64 > cost as f64 * check.len() as f64 {
        Some(radial)
    } else {
        linear
    }
}

fn fit_linear(
    samples: &SpatialSamples,
    xy: &impl Fn(usize) -> [f64; 2],
    rgb: &impl Fn(usize) -> Rgb,
    flat: Rgb,
    id: usize,
) -> Option<RegionPaint> {
    let (train, check) = (&samples.train, &samples.check);
    let mut mean = [0.; 5];
    for &i in train {
        let [x, y] = xy(i);
        let [r, g, b] = rgb(i);
        for (a, v) in mean.iter_mut().zip([x, y, r, g, b]) {
            *a += v
        }
    }
    let [cx, cy, cr, cg, cb] = mean.map(|v| v / train.len() as f64);
    let color = [cr, cg, cb];
    let (mut xx, mut yy, mut cross) = (0., 0., 0.);
    let (mut xc, mut yc) = ([0.; 3], [0.; 3]);
    for &i in train {
        let [x, y] = xy(i);
        let (x, y) = (x - cx, y - cy);
        xx += x * x;
        yy += y * y;
        cross += x * y;
        let c = rgb(i);
        for k in 0..3 {
            xc[k] += x * (c[k] - color[k]);
            yc[k] += y * (c[k] - color[k])
        }
    }
    // Fit one color plane per channel and project them onto their principal spatial axis.
    let det = xx * yy - cross * cross;
    if det <= 0. {
        return None;
    }
    let sx = [0, 1, 2].map(|k| (yy * xc[k] - cross * yc[k]) / det);
    let sy = [0, 1, 2].map(|k| (xx * yc[k] - cross * xc[k]) / det);
    let dot = |u: Rgb, v: Rgb| u.iter().zip(v).map(|(x, y)| x * y).sum::<f64>();
    let angle = (2. * dot(sx, sy)).atan2(dot(sx, sx) - dot(sy, sy)) / 2.;
    let (ay, ax) = angle.sin_cos();
    let proj = |i| {
        let [x, y] = xy(i);
        (x - cx) * ax + (y - cy) * ay
    };
    let (lo, hi) = train.iter().map(|&i| proj(i)).fold(
        (f64::INFINITY, f64::NEG_INFINITY),
        |(lo, hi), t| (lo.min(t), hi.max(t)),
    );
    let endpoint = |t: f64| {
        [0, 1, 2].map(|k| {
            (color[k] + t * (ax * sx[k] + ay * sy[k]))
                .round_ties_even()
                .clamp(0., 255.) as u8
        })
    };
    let (c0, c1) = (endpoint(lo), endpoint(hi));
    if c0 == c1 {
        return None;
    }
    let paint = RegionPaint {
        geometry: GradientGeometry::Linear {
            ends: [lo, hi].map(|t| [cx + t * ax, cy + t * ay]),
        },
        colors: [c0, c1],
    };
    let cost = paint.svg_cost(id);
    let flat = lab(flat);
    let mut gain = 0.;
    for &i in check {
        let t = ((proj(i) - lo) / (hi - lo)).clamp(0., 1.);
        let truth = lab(rgb(i));
        let pred = lab([0, 1, 2].map(|k| (1. - t) * f64::from(c0[k]) + t * f64::from(c1[k])));
        gain += delta_e(truth, flat) - delta_e(truth, pred)
    }
    (gain * samples.count as f64 / check.len() as f64 >= cost as f64).then_some(paint)
}

// Along a circular two-stop ramp, a color channel is affine in the distance to
// the center. Squaring that relation makes the center a linear least-squares
// problem in x²+y², x, y, intensity, and a constant.
fn fit_radial(
    train: &[usize],
    xy: &impl Fn(usize) -> [f64; 2],
    rgb: &impl Fn(usize) -> Rgb,
) -> Option<RegionPaint> {
    let n = train.len().min(256);
    if n < 5 {
        return None;
    }
    let sample = |i| train[i * (train.len() - 1) / (n - 1)];
    let mut lo = [f64::INFINITY; 2];
    let mut hi = [f64::NEG_INFINITY; 2];
    let mut sums = [0.; 3];
    let mut squares = [0.; 3];
    for j in 0..n {
        let i = sample(j);
        let point = xy(i);
        let c = rgb(i);
        for k in 0..2 {
            lo[k] = lo[k].min(point[k]);
            hi[k] = hi[k].max(point[k]);
        }
        for k in 0..3 {
            sums[k] += c[k];
            squares[k] += c[k] * c[k];
        }
    }
    let variance = [0, 1, 2].map(|k| squares[k] - sums[k] * sums[k] / n as f64);
    let mut channel = 0;
    for k in 1..3 {
        if variance[k] > variance[channel] {
            channel = k
        }
    }
    if variance[channel] <= 0. {
        return None;
    }
    let midpoint = [0, 1].map(|k| (lo[k] + hi[k]) / 2.);
    let scale = (hi[0] - lo[0]).max(hi[1] - lo[1]);
    let mut normal = [[0.; 5]; 5];
    let mut rhs = [0.; 5];
    for j in 0..n {
        let i = sample(j);
        let [x, y] = [0, 1].map(|k| (xy(i)[k] - midpoint[k]) / scale);
        let intensity = (rgb(i)[channel] - sums[channel] / n as f64) / 255.;
        let row = [x * x + y * y, x, y, intensity, 1.];
        for k in 0..5 {
            rhs[k] += row[k] * intensity * intensity;
            for l in 0..5 {
                normal[k][l] += row[k] * row[l];
            }
        }
    }
    crate::fitting::solve_normal_equations(&mut normal, &mut rhs);
    if !rhs.iter().all(|v| v.is_finite()) || rhs[0] <= 0. {
        return None;
    }
    let center = [0, 1].map(|k| midpoint[k] - scale * rhs[k + 1] / (2. * rhs[0]));
    let radius = |i| {
        let [x, y] = xy(i);
        (x - center[0]).hypot(y - center[1])
    };
    let (mut inner, mut outer) = (f64::INFINITY, 0.0f64);
    let (mut mean, mut variance) = (0., 0.);
    let mut color = [0.; 3];
    let mut covariance = [0.; 3];
    for (j, &i) in train.iter().enumerate() {
        let r = radius(i);
        inner = inner.min(r);
        outer = outer.max(r);
        let count = (j + 1) as f64;
        let delta = r - mean;
        mean += delta / count;
        variance += delta * (r - mean);
        let c = rgb(i);
        for k in 0..3 {
            color[k] += (c[k] - color[k]) / count;
            covariance[k] += delta * (c[k] - color[k]);
        }
    }
    if !variance.is_finite() || variance <= 0. {
        return None;
    }
    let colors = [inner, outer].map(|r| {
        [0, 1, 2].map(|k| {
            (color[k] + (r - mean) * covariance[k] / variance)
                .round_ties_even()
                .clamp(0., 255.) as u8
        })
    });
    (colors[0] != colors[1]).then_some(RegionPaint {
        geometry: GradientGeometry::Radial {
            center,
            radii: [inner, outer],
        },
        colors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_the_simplest_paint_that_predicts_unseen_tiles() {
        let size = 96;
        let mut samples = SpatialSamples::default();
        for i in 0..size * size {
            samples.add(i, i % size, i / size);
        }
        for kind in 0..3 {
            let bgra = (0..size * size)
                .flat_map(|i| {
                    let (x, y) = ((i % size) as f64 + 0.5, (i / size) as f64 + 0.5);
                    let level = match kind {
                        0 => 120.,
                        1 => 55. + 1.4 * x,
                        _ => 32. + 2. * (x - 37.).hypot(y - 51.),
                    };
                    let c = level.round() as u8;
                    [c, c, c, 255]
                })
                .collect();
            let im = OwnedImage {
                width: size,
                height: size,
                bgra,
            };
            let paint = fit_region(&im, &samples, [120.; 3], 0);
            match kind {
                0 => assert!(paint.is_none()),
                1 => assert!(matches!(
                    paint.unwrap().geometry,
                    GradientGeometry::Linear { .. }
                )),
                _ => match paint.unwrap().geometry {
                    GradientGeometry::Radial { center, .. } => {
                        assert!((center[0] - 37.).hypot(center[1] - 51.) < 0.5)
                    }
                    _ => panic!("expected radial shading"),
                },
            }
        }
    }
}
