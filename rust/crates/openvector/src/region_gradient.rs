//! Fit region paints to source interiors and to the pixel coverage of the fitted contours.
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
    pub middle: Option<(f64, [u8; 3])>,
}
pub type RegionPaints = BTreeMap<usize, RegionPaint>;
fn svg_number(value: f64, places: usize) -> String {
    let text = format!("{value:.places$}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" { return "0".into(); }
    if let Some(fraction) = text.strip_prefix("-0.") { return format!("-.{fraction}"); }
    text.strip_prefix("0.").map_or_else(|| text.to_owned(), |v| format!(".{v}"))
}
impl RegionPaint {
    pub(crate) fn svg_definition(&self, units: f64, bounds: Option<lyon_geom::Box2D<f64>>) -> (&'static str, String) {
        let n = |v: f64| svg_number(v * units, 2);
        let (tag, coordinates, offset) = match self.geometry {
            GradientGeometry::Linear { ends: [[x,y],[u,v]] } => {
                let world = format!(r#"gradientUnits="userSpaceOnUse" x1="{}" y1="{}" x2="{}" y2="{}""#, n(x), n(y), n(u), n(v));
                let coords = bounds.and_then(|b| self.box_coordinates([x*units,y*units], [u*units,v*units], b))
                    .filter(|compact| compact.len() < world.len()).unwrap_or(world);
                ("linearGradient", coords, String::new())
            }
            GradientGeometry::Radial { center: [x, y], radii: [inner, outer] } => (
                "radialGradient",
                format!(r#"gradientUnits="userSpaceOnUse" cx="{}" cy="{}" r="{}""#, n(x), n(y), n(outer)),
                if inner == 0. { String::new() } else { format!(r#" offset="{}""#, svg_number(inner/outer,7)) },
            ),
        };
        let stop = |color: [u8;3]| if color == [0;3] { String::new() } else {
            format!(r#" stop-color="{}""#, crate::document_svg::svg_color(color))
        };
        let middle = self.middle.map(|(t,c)| format!(r#"<stop offset="{}"{}/>"#,svg_number(t,7),stop(c))).unwrap_or_default();
        let space = if coordinates.is_empty() { "" } else { " " };
        (tag, format!(r#"{space}{coordinates}><stop{offset}{}/>{middle}<stop offset="1"{}/></{tag}>"#, stop(self.colors[0]), stop(self.colors[1])))
    }

    /// An SVG linear ramp is an affine scalar field. Translating both ends
    /// along an iso-color line leaves that field unchanged. The extrema of
    /// the rounding error on a rectangle occur at its four corners.
    fn box_coordinates(
        &self,
        start: [f64; 2],
        end: [f64; 2],
        bounds: lyon_geom::Box2D<f64>,
    ) -> Option<String> {
        let [dx, dy] = [end[0] - start[0], end[1] - start[1]];
        let axis_squared = dx * dx + dy * dy;
        if bounds.width() <= 0. || bounds.height() <= 0. || axis_squared == 0. {
            return None;
        }
        let slope_x = dx * bounds.width() / axis_squared;
        let slope_y = dy * bounds.height() / axis_squared;
        let intercept =
            ((bounds.min.x - start[0]) * dx + (bounds.min.y - start[1]) * dy) / axis_squared;
        let du = slope_x / (slope_x * slope_x + slope_y * slope_y);
        let dv = slope_y / (slope_x * slope_x + slope_y * slope_y);
        let slope = |l: [u8; 3], r: [u8; 3], span: f64| {
            (0..3)
                .map(|k| f64::from(l[k].abs_diff(r[k])) / span)
                .fold(0., f64::max)
        };
        let max_channel_slope = match self.middle {
            Some((t, mid)) => slope(self.colors[0], mid, t).max(slope(mid, self.colors[1], 1. - t)),
            None => slope(self.colors[0], self.colors[1], 1.),
        };
        let mut best = None;
        for [u, v] in [
            [0., -intercept / slope_y],
            [-intercept / slope_x, 0.],
            [1. - du, (-intercept - slope_x * (1. - du)) / slope_y],
            [(-intercept + slope_y * dv) / slope_x, -dv],
        ] {
            if !u.is_finite() || !v.is_finite() {
                continue;
            }
            for places in 1..=8 {
                let scale = 10f64.powi(places);
                let rounded = [u, v, u + du, v + dv]
                    .map(|coordinate| (coordinate * scale).round_ties_even() / scale);
                let (rounded_dx, rounded_dy) = (rounded[2] - rounded[0], rounded[3] - rounded[1]);
                let rounded_length_squared = rounded_dx * rounded_dx + rounded_dy * rounded_dy;
                if rounded_length_squared == 0. {
                    continue;
                }
                let error = [[0., 0.], [1., 0.], [0., 1.], [1., 1.]]
                    .into_iter()
                    .map(|[x, y]| {
                        (((x - rounded[0]) * rounded_dx + (y - rounded[1]) * rounded_dy)
                            / rounded_length_squared
                            - (slope_x * x + slope_y * y + intercept))
                            .abs()
                    })
                    .fold(0., f64::max);
                if error * max_channel_slope > 0.5 {
                    continue;
                }
                let mut attrs = Vec::new();
                for ((name, value), default) in ["x1", "y1", "x2", "y2"]
                    .into_iter()
                    .zip(rounded)
                    .zip([0., 0., 1., 0.])
                {
                    if value != default {
                        attrs.push(format!(
                            r#"{name}="{}""#,
                            svg_number(value, places as usize)
                        ));
                    }
                }
                let text = attrs.join(" ");
                if best.as_ref().is_none_or(|s: &String| text.len() < s.len()) {
                    best = Some(text);
                }
                break;
            }
        }
        best
    }

    fn svg_cost(&self, id: usize) -> usize {
        let (tag, body) = self.svg_definition(crate::curve_coverage::PATH_UNITS, None);
        format!(r#"<{tag} id="p{id}""#).len() + body.len()
            + format!(r#" fill="url(#p{id})""#).len() + "<defs></defs>".len()
    }

    pub(crate) fn rgb_at(&self, [x, y]: [f64; 2]) -> Rgb {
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
        let (lo, hi, t) = match self.middle {
            Some((split, c)) if t < split => (self.colors[0], c, t / split),
            Some((split, c)) => (c, self.colors[1], (t - split) / (1. - split)),
            None => (self.colors[0], self.colors[1], t),
        };
        std::array::from_fn(|k| (1. - t) * f64::from(lo[k]) + t * f64::from(hi[k]))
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
    let (lo, hi) = train
        .iter()
        .map(|&i| proj(i))
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), t| {
            (lo.min(t), hi.max(t))
        });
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
        middle: None,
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
        middle: None,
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

#[derive(Clone, Copy, Default)]
struct Moment {
    w: [f64; 3],
    rhs: [[f64; 3]; 2],
}
impl Moment {
    fn add(&mut self, a: Self) {
        for k in 0..3 {
            self.w[k] += a.w[k];
            for j in 0..2 {
                self.rhs[j][k] += a.rhs[j][k];
            }
        }
    }
}
struct Pixel {
    p: [f64; 2],
    flux: f64,
    target: Rgb,
    matte: [Rgb; 2],
    fold: u8,
}
#[derive(Clone, Copy)]
struct Model {
    paint: RegionPaint,
    loss: f64,
}

fn material_model(samples: &[Pixel], fold: Option<u8>, k: usize) -> Option<RegionPaint> {
    let train = |s: &Pixel| fold.is_none_or(|f| f == s.fold);
    let mut mass = 0.;
    let mut center = [0.; 2];
    let mut mean = [0.; 3];
    for s in samples.iter().filter(|s| train(s)) {
        let a = s.flux * s.flux;
        mass += a;
        for j in 0..2 {
            center[j] += a * s.p[j];
        }
        for j in 0..3 {
            mean[j] += s.flux * s.target[j];
        }
    }
    if mass == 0. {
        return None;
    }
    center = center.map(|x| x / mass);
    mean = mean.map(|v| v / mass);
    let (mut xx, mut xy, mut yy) = (0., 0., 0.);
    let mut cross = [[0.; 3]; 2];
    for s in samples.iter().filter(|s| train(s)) {
        let v = [s.flux * (s.p[0] - center[0]), s.flux * (s.p[1] - center[1])];
        xx += v[0] * v[0];
        xy += v[0] * v[1];
        yy += v[1] * v[1];
        for r in 0..2 {
            for c in 0..3 {
                cross[r][c] += v[r] * (s.target[c] - s.flux * mean[c]);
            }
        }
    }
    let angle = (2. * xy).atan2(xx - yy) * 0.5;
    let (sy, cx) = angle.sin_cos();
    let mut axes = vec![[cx, sy], [-sy, cx]];
    let det = xx * yy - xy * xy;
    if det > 0. {
        let sx = [0, 1, 2].map(|i| (yy * cross[0][i] - xy * cross[1][i]) / det);
        let sy = [0, 1, 2].map(|i| (xx * cross[1][i] - xy * cross[0][i]) / det);
        let dot = |a: Rgb, b: Rgb| a.iter().zip(b).map(|(x, y)| x * y).sum::<f64>();
        let angle = (2. * dot(sx, sy)).atan2(dot(sx, sx) - dot(sy, sy)) * 0.5;
        let (y, x) = angle.sin_cos();
        axes.push([x, y]);
    }
    let mut best: Option<Model> = None;
    for axis in axes {
        let project = |s: &Pixel| (s.p[0] - center[0]) * axis[0] + (s.p[1] - center[1]) * axis[1];
        let (lo, hi) = samples
            .iter()
            .map(project)
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), t| {
                (a.min(t), b.max(t))
            });
        if hi <= lo {
            continue;
        }
        let ends = [lo, hi].map(|t| [center[0] + t * axis[0], center[1] + t * axis[1]]);
        let mut bins = [Moment::default(); 256];
        let mut all = Moment::default();
        for s in samples.iter().filter(|s| train(s)) {
            let t = ((project(s) - lo) / (hi - lo)).clamp(0., 1.);
            let a = s.flux * s.flux;
            let rhs = s.target.map(|x| s.flux * x);
            let point = Moment {
                w: [a, a * t, a * t * t],
                rhs: [rhs, rhs.map(|x| x * t)],
            };
            bins[(t * 255.).floor() as usize].add(point);
            all.add(point);
        }
        let mut tail = Moment::default();
        for split in (0..256).rev() {
            tail.add(bins[split]);
            if k == 2 && split != 0
                || k == 3 && (split == 0 || split == 255 || bins[split].w[0] == 0.)
            {
                continue;
            }
            let t = split as f64 / 255.;
            let [a, b, c] = all.w;
            let [d, e, f] = tail.w;
            let m = e - t * d;
            let n = f - t * e;
            let h = [[a, b, m], [b, c, n], [m, n, n - t * m]];
            let rhs = [
                all.rhs[0],
                all.rhs[1],
                [0, 1, 2].map(|j| tail.rhs[1][j] - t * tail.rhs[0][j]),
            ];
            // Eliminate intercept and linear slope before solving the optional hinge.
            let v = c - b * b / a;
            if v <= f64::EPSILON * a {
                continue;
            }
            let g = n - m * b / a;
            let q = h[2][2] - m * m / a - g * g / v;
            if k == 3 && q <= f64::EPSILON * a {
                continue;
            }
            let mut loss = 0.;
            let mut colors = [[0_u8; 3]; 3];
            for j in 0..3 {
                let [u, vv, z] = rhs.map(|r| r[j]);
                let sy = vv - b * u / a;
                let hinge = if k == 3 {
                    (z - m * u / a - g * sy / v) / q
                } else {
                    0.
                };
                let slope = (sy - g * hinge) / v;
                let intercept = (u - b * slope - m * hinge) / a;
                let quant = |c: f64| c.round_ties_even().clamp(0., 255.) as u8;
                colors[0][j] = quant(intercept);
                colors[1][j] = quant(intercept + slope * t);
                colors[2][j] = quant(intercept + slope + hinge * (1. - t));
                let [first, mid, last] = colors.map(|c| f64::from(c[j]));
                let slope = if k == 3 {
                    (mid - first) / t
                } else {
                    last - first
                };
                let beta = [
                    first,
                    slope,
                    if k == 3 {
                        (last - mid) / (1. - t) - slope
                    } else {
                        0.
                    },
                ];
                for i in 0..k {
                    loss +=
                        beta[i] * ((0..k).map(|l| h[i][l] * beta[l]).sum::<f64>() - 2. * rhs[i][j]);
                }
            }
            if best.is_none_or(|p| loss < p.loss) {
                best = Some(Model {
                    loss,
                    paint: RegionPaint {
                        geometry: GradientGeometry::Linear { ends },
                        colors: [colors[0], colors[2]],
                        middle: (k == 3).then_some((t, colors[1])),
                    },
                });
            }
        }
    }
    best.map(|m| m.paint)
}
fn material_gain(samples: &[Pixel], paint: RegionPaint, flat: Rgb, fold: Option<u8>) -> [f64; 2] {
    let mut gains = [0.; 2];
    for s in samples.iter().filter(|s| fold.is_none_or(|v| v == s.fold)) {
        let rgb = paint.rgb_at(s.p);
        for k in 0..3 {
            let d = (rgb[k] - flat[k]) * s.flux;
            for (i, g) in gains.iter_mut().enumerate() {
                *g += s.matte[i][k].abs() - (s.matte[i][k] - d).abs();
            }
        }
    }
    gains
}
pub(crate) fn fit_materials(
    im: &OwnedImage,
    areas: &[Vec<(usize, f32)>],
    colors: &[[u8; 4]],
    paints: &mut RegionPaints,
) {
    let (w, h) = (im.width, im.height);

    let mut image = vec![[0_f32; 4]; w * h];
    for (id, area) in areas.iter().enumerate() {
        let [b, gg, r, a] = colors[id];
        for &(i, cov) in area {
            let amt = cov * (a as f32 / 255.);
            let rgb = paints
                .get(&id)
                .map(|p| p.rgb_at([(i % w) as f64 + 0.5, (i / w) as f64 + 0.5]))
                .unwrap_or([r, gg, b].map(f64::from));
            for k in 0..3 {
                image[i][k] += amt * rgb[k] as f32;
            }
            image[i][3] += amt * 255.;
        }
    }
    let resid = |i: usize, p: [f32; 4]| {
        let d = [2, 1, 0].map(|k| f64::from(im.bgra[4 * i + k]) - f64::from(p[2 - k]));
        let da = f64::from(im.bgra[4 * i + 3]) - f64::from(p[3]);
        [d, d.map(|v| v - da)]
    };
    let mut loss = image
        .iter()
        .enumerate()
        .map(|(i, &p)| resid(i, p).into_iter().flatten().map(f64::abs).sum::<f64>())
        .sum::<f64>();
    // The two RGB mattes contribute six residuals per pixel. For a rounded
    // byte, the expected absolute quantization error is a quarter of a unit.
    let floor = 6. * (w * h) as f64 / 4.;
    let score = |gain: f64, total: f64| {
        4. * (w * h) as f64 * ((total + floor) / ((total - gain).max(0.) + floor)).log2()
    };
    for (id, area) in areas.iter().enumerate() {
        let [b, gg, r, a] = colors[id];
        if a == 0 || paints.contains_key(&id) || area.len() < 4 {
            continue;
        }
        let flat = [r, gg, b].map(f64::from);
        let samples: Vec<_> = area
            .iter()
            .map(|&(i, c)| {
                let wgt = f64::from(c) * f64::from(a) / 255.;
                let matte = resid(i, image[i]);
                Pixel {
                    p: [(i % w) as f64 + 0.5, (i / w) as f64 + 0.5],
                    flux: wgt,
                    target: [0, 1, 2].map(|k| wgt * flat[k] + (matte[0][k] + matte[1][k]) * 0.5),
                    matte,
                    fold: ((i % w + i / w) % 2) as u8,
                }
            })
            .collect();
        let upper = samples
            .iter()
            .flat_map(|s| s.matte.into_iter().flatten())
            .map(f64::abs)
            .sum::<f64>();
        let price = |k: usize| {
            4. * (2. * w.max(h) as f64 + 1.).log2() + 24. * k as f64 + if k == 3 { 8. } else { 0. }
        };
        if score(upper, loss) <= price(2) {
            continue;
        }
        let mut selected = None;
        let mut best = 0.;
        for k in [2, 3] {
            let mut gain = 0.;
            let mut good = true;
            for fold in [0, 1] {
                let Some(model) = material_model(&samples, Some(fold), k) else {
                    good = false;
                    break;
                };
                let mut pair = material_gain(&samples, model, flat, Some(1 - fold));
                let mut mass = 0.;
                let mut rhs = [0.; 3];
                for v in samples.iter().filter(|s| s.fold == fold) {
                    mass += v.flux * v.flux;
                    for j in 0..3 {
                        rhs[j] += v.flux * v.target[j];
                    }
                }
                let solid = rhs.map(|v| (v / mass).round_ties_even().clamp(0., 255.) as u8);
                let null = RegionPaint {
                    geometry: model.geometry,
                    colors: [solid; 2],
                    middle: None,
                };
                let flat_gain = material_gain(&samples, null, flat, Some(1 - fold));
                for j in 0..2 {
                    pair[j] -= flat_gain[j].max(0.);
                }
                if pair.iter().any(|v| *v <= 0.) {
                    good = false;
                    break;
                }
                gain += pair.into_iter().sum::<f64>();
            }
            let benefit = score(gain, loss) - price(k);
            if good && benefit > best {
                if let Some(model) = material_model(&samples, None, k) {
                    let pair = material_gain(&samples, model, flat, None);
                    let total = pair.into_iter().sum();
                    if pair.iter().all(|v| *v > 0.) && score(total, loss) > price(k) {
                        best = benefit;
                        selected = Some((model, total));
                    }
                }
            }
        }
        if let Some((model, total)) = selected {
            for (&(i, _), s) in area.iter().zip(samples.iter()) {
                let c = model.rgb_at(s.p);
                for k in 0..3 {
                    image[i][k] += (s.flux * (c[k] - flat[k])) as f32;
                }
            }
            paints.insert(id, model);
            loss -= total;
        }
    }
}
#[cfg(test)]
mod visible_material_tests {
    use super::*;
    #[test]
    fn a_highlight_predicts_withheld_pixels_through_partial_coverage() {
        let mut pixels = vec![];
        for y in 0..6 {
            for x in 0..5 {
                let flux = if y % 3 == 0 { 0.4 } else { 1. };
                let value = [45., 100., 155., 100., 45.][x];
                pixels.push(Pixel {
                    p: [x as f64 + 0.5, y as f64 + 0.5],
                    flux,
                    target: [value * flux; 3],
                    matte: [[flux * (value - 75.); 3]; 2],
                    fold: ((x + y) % 2) as u8,
                });
            }
        }
        for fold in [0, 1] {
            let p = material_model(&pixels, Some(fold), 3).unwrap();
            assert!(p.middle.is_some());
            for s in pixels.iter().filter(|s| s.fold != fold) {
                assert!((p.rgb_at(s.p)[0] - s.target[0] / s.flux).abs() < 2.);
            }
        }
    }
}

// At integer byte values, a fractional sample's absolute loss equals the
// interpolated loss of its two adjacent integer samples.
struct ByteLoss {
    bins: [f64; 256],
}
impl ByteLoss {
    fn new() -> Self {
        Self { bins: [0.; 256] }
    }
    fn observe(&mut self, value: f64, weight: f64) {
        let x = value.clamp(0., 255.);
        let k = x as usize;
        let upper = weight * (x - k as f64);
        self.bins[k] += weight - upper;
        if k < 255 {
            self.bins[k + 1] += upper;
        }
    }
    fn costs(&mut self) {
        let mut slope = -self.bins.iter().sum::<f64>();
        let mut cost = 0.;
        for slot in &mut self.bins {
            slope += 2. * *slot;
            *slot = cost;
            cost += slope;
        }
    }
}
fn joint_material(
    alpha: &ByteLoss,
    black: &[ByteLoss; 3],
    white: &[ByteLoss; 3],
    old: [u8; 4],
) -> [u8; 4] {
    let mut minimum = 0.;
    let mut optimum = old;
    let mut colors = [0usize; 3];
    for a in 0..256 {
        let mut change = alpha.bins[a] - alpha.bins[old[3] as usize];
        for k in 0..3 {
            let loss = |p: usize| black[k].bins[p] + white[k].bins[255 + p - a];
            // Moving alpha up by one shifts only the white-channel loss one
            // place right. The leftmost minimizer can move only to the right.
            while colors[k] < a && loss(colors[k] + 1) < loss(colors[k]) {
                colors[k] += 1;
            }
            let p = usize::from(old[k]);
            let ao = usize::from(old[3]);
            change += loss(colors[k]) - black[k].bins[p] - white[k].bins[255 + p - ao];
        }
        if change < minimum {
            minimum = change;
            optimum = [colors[0] as u8, colors[1] as u8, colors[2] as u8, a as u8];
        }
    }
    if minimum < -1e-9 { optimum } else { old }
}
pub(crate) fn calibrate_coverage(
    im: &OwnedImage,
    g: &mut FittedGeometry,
    areas: &[Vec<(usize, f32)>],
) {
    if g.regions.iter().all(|r| r.bgra[3] == 255) && im.bgra.chunks_exact(4).all(|p| p[3] == 255) {
        return;
    }
    let mut drawing = vec![[0_f64; 4]; im.width * im.height];
    for (r, area) in g.regions.iter().zip(areas) {
        for &(i, c) in area {
            for (v, byte) in drawing[i].iter_mut().zip(r.bgra) {
                *v += f64::from(c) * f64::from(byte);
            }
        }
    }
    loop {
        let mut changed = false;
        for (r, area) in g.regions.iter_mut().zip(areas) {
            if area.is_empty() {
                continue;
            }
            let old = r.bgra;
            let mut alpha = ByteLoss::new();
            let mut black = std::array::from_fn(|_| ByteLoss::new());
            let mut white = std::array::from_fn(|_| ByteLoss::new());
            for &(i, c) in area {
                let cov = f64::from(c);
                let target = |k: usize| {
                    f64::from(old[k]) + (f64::from(im.bgra[4 * i + k]) - drawing[i][k]) / cov
                };
                let a = target(3);
                alpha.observe(a, cov);
                for k in 0..3 {
                    let p = target(k);
                    black[k].observe(p, cov);
                    white[k].observe(255. + p - a, cov);
                }
            }
            alpha.costs();
            for loss in black.iter_mut().chain(&mut white) {
                loss.costs();
            }
            let after = joint_material(&alpha, &black, &white, old);
            if after == old {
                continue;
            }
            let delta: [f64; 4] = std::array::from_fn(|k| f64::from(after[k]) - f64::from(old[k]));
            for &(i, c) in area {
                for (v, d) in drawing[i].iter_mut().zip(delta) {
                    *v += f64::from(c) * d;
                }
            }
            r.bgra = after;
            changed = true;
        }
        if !changed {
            return;
        }
    }
}
#[cfg(test)]
mod joint_material_tests {
    use super::*;
    #[test]
    fn matches_exhaustive_byte_minimum() {
        let mut a = ByteLoss::new();
        let mut b = std::array::from_fn(|_| ByteLoss::new());
        let mut w = std::array::from_fn(|_| ByteLoss::new());
        for (value, weight) in [(25.3, 0.34), (147.6, 0.33), (293., 0.41), (-10., 0.12)] {
            a.observe(value, weight);
            for k in 0..3 {
                b[k].observe(value * (0.1 + 0.2 * k as f64), weight);
                w[k].observe(255. - value * (0.6 - 0.1 * k as f64), weight);
            }
        }
        a.costs();
        for f in b.iter_mut().chain(&mut w) {
            f.costs();
        }
        let picked = joint_material(&a, &b, &w, [0; 4]);
        let cost = |k: usize, p: usize, alpha: usize| b[k].bins[p] + w[k].bins[255 + p - alpha];
        let actual = |p: [u8; 4]| {
            a.bins[p[3] as usize]
                + (0..3)
                    .map(|k| cost(k, p[k] as usize, p[3] as usize))
                    .sum::<f64>()
        };
        let best = (0..256)
            .map(|alpha| {
                a.bins[alpha]
                    + (0..3)
                        .map(|k| {
                            (0..=alpha)
                                .map(|p| cost(k, p, alpha))
                                .fold(f64::INFINITY, f64::min)
                        })
                        .sum::<f64>()
            })
            .fold(f64::INFINITY, f64::min);
        assert!((actual(picked) - best).abs() < 1e-8);
    }
}
