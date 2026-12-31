//! Fit region paints to source interiors and to the pixel coverage of the fitted contours.
use crate::{contour_fitting::FittedGeometry, curve_coverage::JpegFit, image_resize::OwnedImage};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GradientGeometry {
    Linear { ends: [[f64; 2]; 2] },
    Radial { center: [f64; 2], radii: [f64; 2] },
    /// A unit disk mapped by an affine transform, as in `paint_layers::Axis::Radial`.
    Oval { disk: [f64; 6] },
}
#[derive(Clone, Debug, PartialEq)]
pub struct RegionPaint {
    pub geometry: GradientGeometry,
    pub colors: [[u8; 3]; 2],
    /// Colors between the first and the last, by rising position.
    pub middle: Vec<(f64, [u8; 3])>,
}
pub type RegionPaints = BTreeMap<usize, RegionPaint>;
pub(crate) fn svg_number(value: f64, places: usize) -> String {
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
            GradientGeometry::Oval { disk } => (
                "radialGradient",
                format!(r#"gradientUnits="userSpaceOnUse" cx="0" cy="0" r="1" gradientTransform="matrix({})""#, disk.map(n).join(" ")),
                String::new(),
            ),
        };
        let stop = |color: [u8;3]| if color == [0;3] { String::new() } else {
            format!(r#" stop-color="{}""#, crate::document_svg::svg_color(color))
        };
        let middle = self.middle.iter().map(|&(t,c)| format!(r#"<stop offset="{}"{}/>"#,svg_number(t,7),stop(c))).collect::<String>();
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
        let max_channel_slope = self.stops().zip(self.stops().skip(1)).map(|((t, a), (u, b))| slope(a, b, u - t)).fold(0., f64::max);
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

    /// Where a point lies along the ramp: 0 at its first color and 1 at its last.
    fn position(&self, [x, y]: [f64; 2]) -> f64 {
        match self.geometry {
            GradientGeometry::Linear {
                ends: [[a, b], [u, v]],
            } => ((x - a) * (u - a) + (y - b) * (v - b)) / ((u - a).powi(2) + (v - b).powi(2)),
            GradientGeometry::Radial {
                center: [a, b],
                radii: [inner, outer],
            } => (libm::hypot(x - a, y - b) - inner) / (outer - inner),
            GradientGeometry::Oval { disk: [a, b, c, d, tx, ty] } => {
                let (x, y, area) = (x - tx, y - ty, a * d - b * c);
                libm::hypot((d * x - c * y) / area, (a * y - b * x) / area)
            }
        }
    }

    fn stops(&self) -> impl Iterator<Item = (f64, [u8; 3])> + '_ {
        std::iter::once((0., self.colors[0])).chain(self.middle.iter().copied()).chain([(1., self.colors[1])])
    }

    /// The same paint on a stacked path. A circular ramp begins at its inner radius.
    pub fn gradient(&self, alpha: u8) -> crate::paint_layers::Gradient {
        use crate::paint_layers::{Axis, Gradient};
        let (axis, start) = match self.geometry {
            GradientGeometry::Linear { ends } => (Axis::Linear(ends), 0.),
            GradientGeometry::Radial { center: [x, y], radii: [inner, outer] } => {
                (Axis::Radial([outer, 0., 0., outer, x, y]), inner / outer)
            }
            GradientGeometry::Oval { disk } => (Axis::Radial(disk), 0.),
        };
        let stops = self.stops().map(|(t, [r, g, b])| (start + (1. - start) * t, [b, g, r, alpha])).collect();
        Gradient { axis, stops }
    }

    pub(crate) fn rgb_at(&self, point: [f64; 2]) -> Rgb {
        let t = self.position(point).clamp(0., 1.);
        let i = self.middle.partition_point(|&(u, _)| u <= t);
        let (from, lo) = self.middle[..i].last().copied().unwrap_or((0., self.colors[0]));
        let (to, hi) = self.middle.get(i).copied().unwrap_or((1., self.colors[1]));
        let t = (t - from) / (to - from);
        std::array::from_fn(|k| (1. - t) * f64::from(lo[k]) + t * f64::from(hi[k]))
    }
}

type Rgb = [f64; 3];
// sRGB to D65 Lab. Admission compares the flat and proposed paints in ΔE00.
fn lab(c: Rgb) -> Rgb {
    let [r, g, b] = c.map(|v| {
        let s = v / 255.;
        if s > 0.04045 {
            libm::pow((s + 0.055) / 1.055, 2.4)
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
            libm::cbrt(t)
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
    let g = 1.5 - 0.5 * corr((libm::hypot(a, b) + libm::hypot(c, d)) / 2.);
    let (a, c) = (a * g, c * g);
    let (u, v) = (libm::hypot(a, b), libm::hypot(c, d));
    let (h, j) = (
        libm::atan2(b, a).to_degrees().rem_euclid(360.),
        libm::atan2(d, c).to_degrees().rem_euclid(360.),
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
    let co = |x: f64| libm::cos(x.to_radians());
    let t = 1. - 0.17 * co(hh - 30.) + 0.24 * co(2. * hh) + 0.32 * co(3. * hh + 6.)
        - 0.20 * co(4. * hh - 63.);
    let ll = ((l + m) / 2. - 50.).powi(2);
    let cc = (u + v) / 2.;
    let dl = (m - l) / (1. + 0.015 * ll / (20. + ll).sqrt());
    let dc = (v - u) / (1. + 0.045 * cc);
    let hd = 2. * (u * v).sqrt() * libm::sin(dh.to_radians() / 2.) / (1. + 0.015 * cc * t);
    let rt = -2.
        * corr(cc)
        * libm::sin((60. * libm::exp(-((hh - 275.) / 25.).powi(2))).to_radians());
    (dl * dl + dc * dc + hd * hd + rt * dc * hd).max(0.).sqrt()
}

pub(crate) fn spatial_fold(x: usize, y: usize) -> usize {
    (x / 8 + 3 * (y / 8)) % 4
}

#[derive(Default, Clone)]
struct SpatialSamples {
    all: Vec<usize>,
    train: Vec<usize>,
    check: Vec<usize>,
}
impl SpatialSamples {
    fn add(&mut self, index: usize, x: usize, y: usize) {
        self.all.push(index);
        match spatial_fold(x, y) {
            0 | 1 => self.train.push(index),
            2 => self.check.push(index),
            _ => {}
        }
    }
}

/// `recovered` pixels come from a JPEG, where one region can hold a whole soft shadow.
pub(crate) fn fit(im: &OwnedImage, seg: &[i32], g: &FittedGeometry, recovered: bool) -> RegionPaints {
    let (w, h) = (im.width, im.height);
    let raster = crate::region_data::Raster { width: w, height: h, bgra: &im.bgra };
    let mut samples = vec![SpatialSamples::default(); g.regions.len()];
    let mut marks = samples.clone();
    let mut borders = vec![Vec::new(); g.regions.len()];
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
        } else {
            let [b, g, r_shown] = [0, 1, 2].map(|k| f64::from(im.bgra[4 * i + k]));
            borders[r].push(([x as f64 + 0.5, y as f64 + 0.5], [r_shown, g, b]));
            if !crate::scene_paints::is_blend(raster, i) {
                marks[r].add(i, x, y)
            }
        }
    }
    // An outline too thin to enclose a sample still shows its paint where it does not blend. If
    // a net of thin lines encloses only a few, they lie where lines meet and say little about the
    // rest. `fit_materials` weighs such a region by its cover instead.
    for (inside, marks) in samples.iter_mut().zip(marks) {
        if inside.all.len() < marks.all.len() {
            *inside = if inside.all.is_empty() { marks } else { SpatialSamples::default() };
        }
    }
    crate::curve_coverage::in_order(samples.len(), |r| {
        let [b, green, red, _] = g.regions[r].bgra;
        fit_region(im, &samples[r], [red, green, b].map(f64::from), r, recovered)
            .map(|paint| (r, continued(paint, &borders[r])))
    }).into_iter().flatten().collect()
}

/// Continue a ramp of two colors past the interior of its region, as far as the samples along
/// the border show that it goes on. The tip of a wedge has no interior, so without this it
/// would take the last color that the wide part shows.
fn continued(paint: RegionPaint, border: &[([f64; 2], Rgb)]) -> RegionPaint {
    const STEPS: usize = 32;
    // Far from its center an oval has one color, so it goes on by itself.
    if matches!(paint.geometry, GradientGeometry::Oval { .. }) {
        return paint;
    }
    let [from, to] = paint.colors.map(|c| c.map(f64::from));
    let color = |t: f64| [0, 1, 2].map(|k| from[k] + t * (to[k] - from[k]));
    // How far each end can go, from the end outward. No channel may leave the range of a byte.
    let past = |end: usize| {
        let sign = if end == 0 { -1. } else { 1. };
        let start = end as f64;
        let beyond: Vec<_> = border
            .iter()
            .map(|&(p, seen)| (sign * (paint.position(p) - start), seen))
            .filter(|(d, _)| *d > 0.)
            .collect();
        let mut room = beyond.iter().map(|(d, _)| *d).fold(0., f64::max);
        for k in 0..3 {
            let slope = sign * (to[k] - from[k]);
            if slope != 0. {
                let limit = if slope > 0. { 255. } else { 0. };
                room = room.min((limit - color(start)[k]) / slope);
            }
        }
        if let (0, GradientGeometry::Radial { radii: [inner, outer], .. }) = (end, paint.geometry) {
            room = room.min(inner / (outer - inner));
        }
        let error = |reach: f64| {
            let shown = |d: f64| color(start + sign * d.min(reach));
            beyond.iter().map(|&(d, seen)| {
                shown(d).iter().zip(seen).map(|(a, b)| (a - b).abs()).sum::<f64>()
            }).sum::<f64>()
        };
        // The first of equal errors wins, so a ramp that nothing continues stays as it is.
        (0..=STEPS)
            .map(|step| room * step as f64 / STEPS as f64)
            .min_by(|a, b| error(*a).total_cmp(&error(*b)))
            .map_or(start, |reach| start + sign * reach)
    };
    let ends = [past(0), past(1)];
    let along = |a: f64, b: f64| ends.map(|t| a + t * (b - a));
    RegionPaint {
        geometry: match paint.geometry {
            GradientGeometry::Linear { ends: [[a, b], [u, v]] } => {
                let ([x, w], [y, z]) = (along(a, u), along(b, v));
                GradientGeometry::Linear { ends: [[x, y], [w, z]] }
            }
            GradientGeometry::Radial { center, radii: [inner, outer] } => {
                GradientGeometry::Radial { center, radii: along(inner, outer) }
            }
            oval @ GradientGeometry::Oval { .. } => oval,
        },
        colors: ends.map(|t| color(t).map(|v| v.round_ties_even().clamp(0., 255.) as u8)),
        middle: paint.middle,
    }
}

/// Choose a kind of ramp by how well one fitted on some tiles predicts others. Then fit that
/// kind on the whole region: the tiles can lie on one side of it, and a ramp that ends with
/// them would leave the other side flat.
fn fit_region(
    im: &OwnedImage,
    samples: &SpatialSamples,
    flat: Rgb,
    id: usize,
    recovered: bool,
) -> Option<RegionPaint> {
    let (train, check) = (&samples.train, &samples.check);
    let w = im.width;
    if train.len() < 4 || check.is_empty() {
        return None;
    }
    let rgb = |i: usize| [2, 1, 0].map(|k| im.bgra[4 * i + k] as f64);
    let xy = |i: usize| [(i % w) as f64 + 0.5, (i / w) as f64 + 0.5];
    let flat = lab(flat);
    let pays = |paint: &RegionPaint, prior: Option<&RegionPaint>| {
        let gain = check
            .iter()
            .map(|&i| {
                let (truth, point) = (lab(rgb(i)), xy(i));
                let prior = prior.map_or(flat, |p| lab(p.rgb_at(point)));
                delta_e(truth, prior) - delta_e(truth, lab(paint.rgb_at(point)))
            })
            .sum::<f64>();
        gain * samples.all.len() as f64 > (paint.svg_cost(id) * check.len()) as f64
    };
    let linear = fit_linear(train, &xy, &rgb).filter(|p| pays(p, None));
    let radial = fit_radial(train, &xy, &rgb).filter(|p| pays(p, linear.as_ref()));
    let fit_oval = |samples: &[usize]| {
        let shown = |i| crate::smooth_surface::Sample { p: xy(i), rgb: rgb(i), weight: 1. };
        crate::smooth_surface::Surface::fit(samples, shown).map(|s| s.paint())
    };
    let oval = if recovered { fit_oval(train).filter(|p| pays(p, radial.as_ref().or(linear.as_ref()))) } else { None };
    if oval.is_some() {
        fit_oval(&samples.all)
    } else if radial.is_some() {
        fit_radial(&samples.all, &xy, &rgb)
    } else {
        linear.and_then(|_| fit_linear(&samples.all, &xy, &rgb))
    }
}

fn fit_linear(
    samples: &[usize],
    xy: &impl Fn(usize) -> [f64; 2],
    rgb: &impl Fn(usize) -> Rgb,
) -> Option<RegionPaint> {
    let mut mean = [0.; 5];
    for &i in samples {
        let [x, y] = xy(i);
        let [r, g, b] = rgb(i);
        for (a, v) in mean.iter_mut().zip([x, y, r, g, b]) {
            *a += v
        }
    }
    let [cx, cy, cr, cg, cb] = mean.map(|v| v / samples.len() as f64);
    let color = [cr, cg, cb];
    let (mut xx, mut yy, mut cross) = (0., 0., 0.);
    let (mut xc, mut yc) = ([0.; 3], [0.; 3]);
    for &i in samples {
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
    let angle = libm::atan2(2. * dot(sx, sy), dot(sx, sx) - dot(sy, sy)) / 2.;
    let (ay, ax) = libm::sincos(angle);
    let proj = |i| {
        let [x, y] = xy(i);
        (x - cx) * ax + (y - cy) * ay
    };
    let (lo, hi) = samples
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
    (c0 != c1).then_some(RegionPaint {
        geometry: GradientGeometry::Linear {
            ends: [lo, hi].map(|t| [cx + t * ax, cy + t * ay]),
        },
        colors: [c0, c1],
        middle: vec![],
    })
}

// Along a circular two-stop ramp, a color channel is affine in the distance to
// the center. Squaring that relation makes the center a linear least-squares
// problem in x²+y², x, y, intensity, and a constant.
fn fit_radial(
    samples: &[usize],
    xy: &impl Fn(usize) -> [f64; 2],
    rgb: &impl Fn(usize) -> Rgb,
) -> Option<RegionPaint> {
    let n = samples.len().min(256);
    if n < 5 {
        return None;
    }
    let sample = |i| samples[i * (samples.len() - 1) / (n - 1)];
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
        libm::hypot(x - center[0], y - center[1])
    };
    let (mut inner, mut outer) = (f64::INFINITY, 0.0f64);
    let (mut mean, mut variance) = (0., 0.);
    let mut color = [0.; 3];
    let mut covariance = [0.; 3];
    for (j, &i) in samples.iter().enumerate() {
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
        middle: vec![],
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
            let paint = fit_region(&im, &samples, [120.; 3], 0, false);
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

    #[test]
    fn a_ramp_goes_on_only_where_the_border_does() {
        let paint = RegionPaint {
            geometry: GradientGeometry::Linear { ends: [[10., 0.], [20., 0.]] },
            colors: [[100; 3], [120; 3]],
            middle: vec![],
        };
        // The tip on the right goes on to 160. The border on the left stays at the first color.
        let border: Vec<_> = (0..40)
            .map(|x| ([f64::from(x), 1.], [if x < 10 { 100. } else { 80. + 2. * f64::from(x) }; 3]))
            .collect();
        let longer = continued(paint, &border);
        assert_eq!(longer.rgb_at([2., 0.]), [100.; 3]);
        for x in 10..40 {
            let shown = longer.rgb_at([f64::from(x), 0.])[0];
            assert!((shown - (80. + 2. * f64::from(x))).abs() <= 1., "{x}: {shown}");
        }
    }

    #[test]
    fn a_ramp_reaches_both_ends_of_its_region() {
        // Rows 0 to 15 fit the first ramp, and rows 24 to 29 check it.
        let (width, height) = (24, 30);
        let level = |i: usize| 40. + 6. * (i / width) as f64;
        let bgra = (0..width * height).flat_map(|i| [level(i) as u8, level(i) as u8, level(i) as u8, 255]).collect();
        let mut samples = SpatialSamples::default();
        for i in (0..width * height).filter(|i| (8..16).contains(&(i % width))) {
            samples.add(i, i % width, i / width);
        }
        let paint = fit_region(&OwnedImage { width, height, bgra }, &samples, [127.; 3], 0, false).unwrap();
        for i in samples.all {
            let shown = paint.rgb_at([(i % width) as f64 + 0.5, (i / width) as f64 + 0.5])[0];
            assert!((shown - level(i)).abs() <= 1., "{i}: {shown}");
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
    /// The source color, whatever else the pixel holds.
    seen: Rgb,
    /// The region covers the whole pixel, to within one byte step.
    solid: bool,
    /// So it does with all the pixels around, so no outline error reaches this one.
    inner: bool,
}
struct Model {
    paint: RegionPaint,
    loss: f64,
}

/// Split pixels in two halves, to fit a ramp on one and test it on the other. Each half gets
/// one pixel of every horizontal pair, by a fixed scramble. The halves of a regular pattern
/// line up with strokes at some angle: at 45 degrees each half of a checkerboard is a set of
/// lines along the stroke, and may hold too little of its width to show the shading across it.
fn fold(x: usize, y: usize) -> u8 {
    let mut side = (x as u32 / 2).wrapping_mul(0x9e37_79b1).wrapping_add((y as u32).wrapping_mul(0x85eb_ca77));
    side = (side ^ (side >> 15)).wrapping_mul(0xc2b2_ae3d) >> 13;
    ((x as u32 ^ side) & 1) as u8
}

/// A thin stroke is mostly pixels that it covers in part.
fn is_mostly_solid(samples: &[Pixel]) -> bool {
    let weight = |solid: bool| {
        samples.iter().filter(|s| s.solid == solid).map(|s| s.flux * s.flux).sum::<f64>()
    };
    weight(true) > weight(false)
}

/// Fit a ramp of `k` colors. With `half`, fit its colors on the pixels of one fold only, along
/// the direction of a ramp fitted on all of them: half of a thin stroke's pixels can suggest
/// another direction by chance.
fn material_model(samples: &[Pixel], half: Option<(u8, [f64; 2])>, k: usize) -> Option<RegionPaint> {
    // A partly covered pixel also carries the error of the fitted outline, so it
    // must not stretch a ramp or color its end. In a thin stroke such pixels are
    // the better evidence.
    let only_solid = is_mostly_solid(samples);
    let evidence = |s: &Pixel| s.solid || !only_solid;
    let train = |s: &Pixel| evidence(s) && half.is_none_or(|(fold, _)| fold == s.fold);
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
    let angle = libm::atan2(2. * xy, xx - yy) * 0.5;
    let (sy, cx) = libm::sincos(angle);
    let mut axes = vec![[cx, sy], [-sy, cx]];
    let det = xx * yy - xy * xy;
    if det > 0. {
        let sx = [0, 1, 2].map(|i| (yy * cross[0][i] - xy * cross[1][i]) / det);
        let sy = [0, 1, 2].map(|i| (xx * cross[1][i] - xy * cross[0][i]) / det);
        let dot = |a: Rgb, b: Rgb| a.iter().zip(b).map(|(x, y)| x * y).sum::<f64>();
        let angle = libm::atan2(2. * dot(sx, sy), dot(sx, sx) - dot(sy, sy)) * 0.5;
        let (y, x) = libm::sincos(angle);
        axes.push([x, y]);
    }
    if let Some((_, axis)) = half {
        axes = vec![axis];
    }
    let range = [0, 1, 2].map(|j| {
        samples.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), s| {
            (lo.min(s.seen[j]), hi.max(s.seen[j]))
        })
    });
    // The same for the difference of two channels, or the ramp could mix the red of one pixel
    // with the green of another into a hue that none shows. The average pixel lies inside.
    let differences = |c: Rgb| [c[0] - c[1], c[1] - c[2], c[2] - c[0]];
    let hues = [0, 1, 2].map(|j| {
        samples.iter().map(|s| differences(s.seen)[j]).fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), d| {
            (lo.min(d), hi.max(d))
        })
    });
    let weight = samples.iter().map(|s| s.flux).sum::<f64>();
    let average = [0, 1, 2].map(|j| samples.iter().map(|s| s.flux * s.seen[j]).sum::<f64>() / weight);
    // Limiting each channel on its own turns a dark gray into a green where only green has no room.
    // So the limited color also takes no more hue than the one that was `asked` for.
    let with_shown_hue = |c: Rgb, asked: Rgb| {
        let (from, to, asked) = (differences(average), differences(c), differences(asked));
        // Allow one level of rounding in each channel.
        let share = (0..3).fold(1_f64, |share, j| {
            let step = to[j] - from[j];
            let room = if step > 0. {
                hues[j].1.min(asked[j].max(from[j])) + 2. - from[j]
            } else {
                from[j] - hues[j].0.max(asked[j].min(from[j])) + 2.
            };
            share.min(room / step.abs().max(f64::MIN_POSITIVE))
        });
        [0, 1, 2].map(|j| average[j] + share * (c[j] - average[j]))
    };
    // The ramp ends at the last pixels with at least half the cover of the fullest one. Beyond
    // them, slivers of pixels that a neighbor paints would set its end color.
    let most = samples.iter().filter(|s| evidence(s)).map(|s| s.flux).fold(0., f64::max);
    let mut best: Option<Model> = None;
    for axis in axes {
        let project = |s: &Pixel| (s.p[0] - center[0]) * axis[0] + (s.p[1] - center[1]) * axis[1];
        let (lo, hi) = samples
            .iter()
            .filter(|s| evidence(s) && 2. * s.flux >= most)
            .map(project)
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), t| {
                (a.min(t), b.max(t))
            });
        if hi <= lo {
            continue;
        }
        // One pixel reports one average color. Across a strip that is narrower than a
        // pixel per ramp color, the outline's error at each side would set the colors.
        // Partly covered pixels alone carry that error too, and a small one asks for
        // colors far outside the drawing. Such a ramp stays within the colors its pixels show.
        let (mut paint, mut first, mut second) = (0., 0., 0.);
        for s in samples {
            let t = project(s);
            paint += s.flux;
            first += s.flux * t;
            second += s.flux * t * t;
        }
        // An even row of n pixels has variance (n * n - 1) / 12.
        let variance = second / paint - (first / paint).powi(2);
        let narrow = 12. * variance + 1. < (k * k) as f64 - 1e-6;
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
            let mut exact = [[0.; 3]; 3];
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
                exact[0][j] = intercept;
                exact[1][j] = intercept + slope * t;
                exact[2][j] = intercept + slope + hinge * (1. - t);
            }
            let colors = exact.map(|c| {
                if !narrow && only_solid {
                    return c.map(|v| v.round_ties_even().clamp(0., 255.) as u8);
                }
                // Allow one level of rounding on either side.
                let shown = [0, 1, 2].map(|j| {
                    let (lo, hi) = ((range[j].0 - 1.).ceil().max(0.), (range[j].1 + 1.).floor().min(255.));
                    c[j].round_ties_even().clamp(lo, hi)
                });
                with_shown_hue(shown, c).map(|v| v.round_ties_even() as u8)
            });
            let mut loss = 0.;
            for j in 0..3 {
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
            if best.as_ref().is_none_or(|p| loss < p.loss) {
                best = Some(Model {
                    loss,
                    paint: RegionPaint {
                        geometry: GradientGeometry::Linear { ends },
                        colors: [colors[0], colors[2]],
                        middle: if k == 3 { vec![(t, colors[1])] } else { vec![] },
                    },
                });
            }
        }
    }
    best.map(|m| m.paint)
}
/// The mix of three colors that is nearest to `target`.
fn nearest_mixture(target: Rgb, colors: [Rgb; 3]) -> Rgb {
    let [a, b, c] = colors;
    let from = |p: Rgb, q: Rgb| [0, 1, 2].map(|i| q[i] - p[i]);
    let dot = |p: Rgb, q: Rgb| p.iter().zip(q).map(|(x, y)| x * y).sum::<f64>();
    let (u, v, t) = (from(a, b), from(a, c), from(a, target));
    let (uu, uv, vv) = (dot(u, u), dot(u, v), dot(v, v));
    let det = uu * vv - uv * uv;
    let x = (vv * dot(u, t) - uv * dot(v, t)) / det;
    let y = (uu * dot(v, t) - uv * dot(u, t)) / det;
    if det > 1e-9 * uu * vv && x >= 0. && y >= 0. && x + y <= 1. {
        return [0, 1, 2].map(|i| a[i] + x * u[i] + y * v[i]);
    }
    // Otherwise it lies on an edge of the triangle.
    let on_edge = |p: Rgb, q: Rgb| {
        let d = from(p, q);
        let share = (dot(d, from(p, target)) / dot(d, d).max(f64::MIN_POSITIVE)).clamp(0., 1.);
        [0, 1, 2].map(|i| p[i] + share * d[i])
    };
    let miss = |p: &Rgb| dot(from(*p, target), from(*p, target));
    [on_edge(a, b), on_edge(b, c), on_edge(a, c)]
        .into_iter()
        .min_by(|p, q| miss(p).total_cmp(&miss(q)))
        .unwrap()
}
fn color_gain(s: &Pixel, rgb: Rgb, flat: Rgb) -> [f64; 2] {
    s.matte.map(|matte| {
        (0..3).map(|k| matte[k].abs() - (matte[k] - (rgb[k] - flat[k]) * s.flux).abs()).sum()
    })
}

fn material_gain<'a>(
    samples: impl Iterator<Item = &'a Pixel>,
    paint: &RegionPaint,
    flat: Rgb,
) -> [f64; 2] {
    let mut gains = [0.; 2];
    for s in samples {
        for (sum, gain) in gains.iter_mut().zip(color_gain(s, paint.rgb_at(s.p), flat)) {
            *sum += gain;
        }
    }
    gains
}

fn matte_residual(pixel: &[u8; 4], rgba: [f32; 4]) -> [[f64; 3]; 2] {
    let d = [2, 1, 0].map(|k| f64::from(pixel[k]) - f64::from(rgba[2 - k]));
    let da = f64::from(pixel[3]) - f64::from(rgba[3]);
    [d, d.map(|v| v - da)]
}

/// Compare premultiplied RGBA predictions with the BGRA source on both mattes.
pub(crate) fn material_error(im: &OwnedImage, pixels: impl IntoIterator<Item = [f32; 4]>) -> f64 {
    im.bgra.as_chunks::<4>().0.iter().zip(pixels)
        .map(|(pixel, rgba)| matte_residual(pixel, rgba).into_iter().flatten().map(f64::abs).sum::<f64>())
        .sum()
}

/// Compare two drawings of one image, by two measures at once: the plain error, and the error
/// left when an edge may run anywhere within half a pixel, which is all that a hard-edged pixel
/// can tell. By the first alone, a drawing that copies the pixel steps beats a smooth one. By
/// the second alone, a slightly crooked edge costs nothing. Their product weighs both.
pub(crate) fn drawing_error(im: &OwnedImage, pixels: impl IntoIterator<Item = [f32; 4]>) -> f64 {
    let source = im.bgra.as_chunks::<4>().0;
    let (w, h) = (im.width, im.height);
    let (mut plain, mut loose) = (0., 0.);
    for (i, rgba) in pixels.into_iter().enumerate() {
        let off = matte_residual(&source[i], rgba);
        let near = [(i % w > 0).then(|| i - 1), (i % w + 1 < w).then(|| i + 1), i.checked_sub(w), (i / w + 1 < h).then(|| i + w)];
        let error = off.iter().flatten().map(|v| v.abs()).sum::<f64>();
        plain += error;
        loose += near.into_iter().flatten().filter(|&j| source[j] != source[i]).map(|j| {
            let [b, g, r, a] = source[j].map(f32::from);
            let step = matte_residual(&source[i], [r, g, b, a]);
            let along = |a: &[[f64; 3]; 2], b: &[[f64; 3]; 2]| -> f64 { a.iter().flatten().zip(b.iter().flatten()).map(|(a, b)| a * b).sum() };
            let share = (along(&off, &step) / along(&step, &step)).clamp(0., 0.5);
            off.iter().flatten().zip(step.iter().flatten()).map(|(v, d)| (v - share * d).abs()).sum::<f64>()
        }).fold(error, f64::min);
    }
    plain * loose
}

/// Before the outlines are refined, `rough_outlines` asks each ramp to show away from them too.
pub(crate) fn fit_materials(
    im: &OwnedImage,
    areas: &[Vec<(usize, f32)>],
    colors: &[[u8; 4]],
    paints: &mut RegionPaints,
    rough_outlines: bool,
    jpeg: Option<JpegFit<'_>>,
) -> Vec<[f32; 4]> {
    let (w, h) = (im.width, im.height);
    let mean_variance = match jpeg {
        Some(JpegFit::Shaded(evidence)) => Some(evidence.mean_variance()),
        _ => None,
    };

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
    let mut loss = material_error(im, image.iter().copied());
    let source = im.bgra.as_chunks::<4>().0;
    // The two RGB mattes contribute six residuals per pixel. For a rounded
    // byte, the expected absolute quantization error is a quarter of a unit.
    let floor = 6. * (w * h) as f64 / 4.;
    let solid = |cov: f32| cov >= 254. / 255.;
    let mut covered = vec![usize::MAX; w * h];
    // The regions at pixel `i` are `present[starts[i]..starts[i + 1]]`.
    let mut starts = vec![0; w * h + 1];
    for &(i, _) in areas.iter().flatten() {
        starts[i] += 1;
    }
    let mut total = 0;
    for start in &mut starts {
        total += *start;
        *start = total;
    }
    let mut present = vec![0; total];
    for (id, area) in areas.iter().enumerate() {
        for &(i, _) in area {
            starts[i] -= 1;
            present[starts[i]] = id;
        }
    }
    let score = |gain: f64, total: f64| {
        4. * (w * h) as f64 * libm::log2((total + floor) / ((total - gain).max(0.) + floor))
    };
    for (id, area) in areas.iter().enumerate() {
        let [b, gg, r, a] = colors[id];
        if a == 0 || paints.contains_key(&id) || area.len() < 4 {
            continue;
        }
        let flat = [r, gg, b].map(f64::from);
        for &(i, cov) in area {
            if solid(cov) {
                covered[i] = id;
            }
        }
        let inner = |i: usize| {
            let (x, y) = (i % w, i / w);
            (y.saturating_sub(1)..=(y + 1).min(h - 1)).all(|y| {
                (x.saturating_sub(1)..=(x + 1).min(w - 1)).all(|x| covered[y * w + x] == id)
            })
        };
        let seen = |i: usize| {
            let [b, g, r, a] = source[i].map(f64::from);
            if a > 0. { [r, g, b].map(|v| v * 255. / a) } else { flat }
        };
        // The spatial fit above already tested gradients on whole blocks.
        // On broad, uniform JPEG regions a second fit to the edge pixels
        // would turn color bleed into a gradient. A thin stroke still needs
        // those samples to show its own shading.
        if let Some(variance) = mean_variance {
            let mut spread = crate::jpeg_input::shading::Spread::default();
            for &(i, _) in area {
                if inner(i) {
                    spread.add(seen(i));
                }
            }
            if spread.count * 2 > area.len() && spread.variance() <= variance {
                continue;
            }
        }
        let samples: Vec<_> = area
            .iter()
            .map(|&(i, c)| {
                let wgt = f64::from(c) * f64::from(a) / 255.;
                let matte = matte_residual(&source[i], image[i]);
                Pixel {
                    p: [(i % w) as f64 + 0.5, (i / w) as f64 + 0.5],
                    flux: wgt,
                    target: [0, 1, 2].map(|k| wgt * flat[k] + (matte[0][k] + matte[1][k]) * 0.5),
                    matte,
                    fold: fold(i % w, i / w),
                    seen: seen(i),
                    solid: solid(c),
                    inner: inner(i),
                }
            })
            .collect();
        let upper = samples
            .iter()
            .flat_map(|s| s.matte.into_iter().flatten())
            .map(f64::abs)
            .sum::<f64>();
        let price = |k: usize| {
            4. * libm::log2(2. * w.max(h) as f64 + 1.) + 24. * k as f64 + if k == 3 { 8. } else { 0. }
        };
        if score(upper, loss) <= price(2) {
            continue;
        }
        // Where a thin stroke touches another region, its pixels hold some of the other's color.
        // A third region there may add its color too. If what the neighbor's color adds to such a
        // mix explains those pixels as well as a ramp does, and the ramp beats one flat color
        // nowhere else, drop it, unless the neighbor runs along the stroke.
        let thin = !is_mostly_solid(&samples);
        let beside_one_neighbor = |model: &RegionPaint, k: usize| {
            let mut touching = BTreeMap::<usize, Vec<usize>>::new();
            let mut around = vec![vec![]; area.len()];
            for (n, &(i, _)) in area.iter().enumerate() {
                let (x, y) = (i % w, i / w);
                for y in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                    for j in y * w + x.saturating_sub(1)..=y * w + (x + 1).min(w - 1) {
                        for &other in &present[starts[j]..starts[j + 1]] {
                            let touching = touching.entry(other).or_default();
                            if other != id && touching.last() != Some(&n) {
                                touching.push(n);
                                around[n].push(other);
                            }
                        }
                    }
                }
            }
            let weight = samples.iter().map(|s| s.flux).sum::<f64>();
            touching.into_iter().any(|(other, touching)| {
                let color = |id: usize| {
                    let [b, g, r, _] = colors[id].map(f64::from);
                    [r, g, b]
                };
                let (mut part, mut mixed, mut ramp) = (0., 0., 0.);
                for &n in &touching {
                    let s = &samples[n];
                    part += s.flux;
                    let best = |second: Rgb| {
                        let thirds = around[n].iter().filter(|third| **third != other).map(|third| color(*third));
                        thirds
                            .chain([flat])
                            .map(|third| {
                                let mixture = nearest_mixture(s.target.map(|v| v / s.flux), [flat, second, third]);
                                color_gain(s, mixture, flat).into_iter().sum::<f64>()
                            })
                            .fold(f64::NEG_INFINITY, f64::max)
                    };
                    mixed += best(color(other)) - best(flat);
                    ramp += color_gain(s, model.rgb_at(s.p), flat).into_iter().sum::<f64>();
                }
                if 2. * part >= weight || mixed < ramp {
                    return false;
                }
                let rest = || samples.iter().enumerate().filter(|(n, _)| touching.binary_search(n).is_err()).map(|(_, s)| s);
                // The gain counts absolute errors, so the best single color is the median.
                let half = rest().map(|s| s.flux).sum::<f64>() / 2.;
                let even = [0, 1, 2].map(|c| {
                    let mut shown: Vec<_> = rest().map(|s| (s.target[c] / s.flux, s.flux)).collect();
                    shown.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
                    let mut below = 0.;
                    let middle = shown.iter().find(|(_, flux)| { below += flux; below >= half });
                    middle.map_or(0, |(v, _)| v.round_ties_even().clamp(0., 255.) as u8)
                });
                let even = RegionPaint { geometry: model.geometry, colors: [even; 2], middle: vec![] };
                let gain = |paint: &RegionPaint| material_gain(rest(), paint, flat).into_iter().sum::<f64>();
                score(gain(model) - gain(&even).max(0.), loss) <= price(k)
            })
        };
        let mut selected = None;
        let mut best = 0.;
        for k in [2, 3] {
            let Some(model) = material_model(&samples, None, k) else {
                continue;
            };
            let pair = material_gain(samples.iter(), &model, flat);
            let total: f64 = pair.into_iter().sum();
            if pair.iter().any(|v| *v <= 0.) || score(total, loss) <= price(k) {
                continue;
            }
            // A rough outline can look shaded. Even after refinement an extra
            // stop can fit JPEG color bleed at one end of an otherwise flat fill.
            if rough_outlines || (matches!(jpeg, Some(JpegFit::Flat(_))) && k > 2) {
                let away = material_gain(samples.iter().filter(|s| s.inner), &model, flat);
                if away.iter().sum::<f64>() < 0. { continue; }
            }
            let GradientGeometry::Linear { ends: [from, to] } = model.geometry else {
                continue;
            };
            let length = libm::hypot(to[0] - from[0], to[1] - from[1]);
            let axis = [0, 1].map(|j| (to[j] - from[j]) / length);
            // Errors on withheld pixels, summed over both halves for each matte.
            let mut gain = [0.; 2];
            for fold in [0, 1] {
                let Some(model) = material_model(&samples, Some((fold, axis)), k) else {
                    gain = [f64::NEG_INFINITY; 2];
                    break;
                };
                let other = || samples.iter().filter(|s| s.fold != fold);
                let pair = material_gain(other(), &model, flat);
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
                    middle: vec![],
                };
                let flat_gain = material_gain(other(), &null, flat);
                for j in 0..2 {
                    gain[j] += pair[j] - flat_gain[j].max(0.);
                }
            }
            let benefit = score(gain.into_iter().sum(), loss) - price(k);
            if gain.iter().all(|v| *v > 0.) && benefit > best && !(thin && beside_one_neighbor(&model, k)) {
                best = benefit;
                selected = Some((model, total));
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
    image
}
#[cfg(test)]
mod visible_material_tests {
    use super::*;
    #[test]
    fn both_mattes_measure_the_same_source_in_bgra_order() {
        let im = OwnedImage { width: 1, height: 1, bgra: vec![10, 30, 70, 100] };
        let matching = [[70., 30., 10., 100.]];
        assert_eq!(material_error(&im, matching), 0.);
        // The channel errors sum to nine on black. The six-unit opacity
        // difference changes that sum to seventeen on white.
        assert_eq!(material_error(&im, [[74., 25., 10., 94.]]), 26.);
    }

    #[test]
    fn a_rough_outline_does_not_invent_a_ramp() {
        // A dark band on white. Its outline lies half a pixel too high, so the first row
        // of the band, half white in the source, counts as fully covered.
        let (w, h) = (24, 12);
        let fit = |rough: bool, jpeg, value: &dyn Fn(usize) -> u8| {
            let row = |y: usize| if (3..9).contains(&y) { value(y) } else { 255 };
            let bgra = (0..w * h).flat_map(|i| [row(i / w), row(i / w), row(i / w), 255]).collect();
            let im = OwnedImage { width: w, height: h, bgra };
            let area = |band: bool| {
                let inside = move |i: &usize| (3..9).contains(&(i / w)) == band;
                (0..w * h).filter(inside).map(|i| (i, 1.)).collect::<Vec<_>>()
            };
            let mut paints = RegionPaints::default();
            let colors = [[255; 4], [60, 60, 60, 255]];
            fit_materials(&im, &[area(false), area(true)], &colors, &mut paints, rough, jpeg);
            paints.contains_key(&1)
        };
        let band = |y: usize| if y == 3 { 158 } else { 60 };
        assert!(fit(false, None, &band));
        assert!(!fit(true, None, &band));
        // In a flat JPEG the same light row can come from edge bleed
        // even when the final outline is in the right place.
        assert!(!fit(false, Some(JpegFit::Flat(None)), &band));
        // A real ramp also shows inside the band.
        let ramp = |y: usize| 20 + 16 * (y as u8 - 3);
        assert!(fit(true, None, &ramp));
        assert!(fit(false, Some(JpegFit::Flat(None)), &ramp));
    }

    #[test]
    fn an_outline_error_does_not_invent_a_rim_color() {
        // The outline is off in the first column, so its residual asks for a near-black paint.
        // The solid pixels run from 124 to 148.
        let pixels: Vec<_> = (0..8 * 12)
            .map(|i| {
                let (x, y) = (i % 8, i / 8);
                let flux = if x == 0 { 0.6 } else { 1. };
                let paint = if x == 0 { 10. } else { 120. + 4. * x as f64 };
                Pixel {
                    p: [x as f64 + 0.5, y as f64 + 0.5],
                    flux,
                    target: [paint * flux; 3],
                    matte: [[0.; 3]; 2],
                    fold: ((x + y) % 2) as u8,
                    seen: [paint; 3],
                    solid: x != 0,
                    inner: false,
                }
            })
            .collect();
        for k in [2, 3] {
            let paint = material_model(&pixels, None, k).unwrap();
            assert!(pixels.iter().all(|s| paint.rgb_at(s.p)[0] >= 124.), "{paint:?}");
        }
    }

    #[test]
    fn a_strip_that_should_be_darker_does_not_turn_green() {
        // A gray strip drawn a little too narrow asks for a darker gray toward one end. Its last
        // pixel is green, so red and blue could go much further down than green.
        let pixels: Vec<_> = (0..24)
            .map(|y| {
                let green = y == 23;
                let seen = if green { [55., 138., 55.] } else { [120.; 3] };
                let flux = 0.9;
                let asked = if green { seen } else { [40. + 4. * y as f64; 3] };
                Pixel {
                    p: [0.5, y as f64 + 0.5],
                    flux,
                    target: asked.map(|v| v * flux),
                    matte: [[0.; 3]; 2],
                    fold: (y % 2) as u8,
                    seen,
                    solid: false,
                    inner: false,
                }
            })
            .collect();
        for k in [2, 3] {
            let paint = material_model(&pixels, None, k).unwrap();
            let [r, g, b] = paint.rgb_at([0.5, 0.5]);
            assert!(g - r.min(b) < 16., "{paint:?}");
        }
    }

    #[test]
    fn a_strip_one_pixel_wide_invents_no_color() {
        // The outline sits a little too far left, so the faint side pixels ask for a
        // paint far lighter than any sample on one side and darker on the other.
        let pixels: Vec<_> = (0..3 * 12)
            .map(|i| {
                let (x, y) = (i % 3, i / 3);
                let flux = [0.1, 0.9, 0.1][x];
                Pixel {
                    p: [x as f64 + 0.5, y as f64 + 0.5],
                    flux,
                    target: [[250., 120., 0.][x] * flux; 3],
                    matte: [[0.; 3]; 2],
                    fold: ((x + y) % 2) as u8,
                    seen: [[100., 120., 140.][x]; 3],
                    solid: false,
                    inner: false,
                }
            })
            .collect();
        for k in [2, 3] {
            let paint = material_model(&pixels, None, k).unwrap();
            for s in &pixels {
                assert!((99. ..=141.).contains(&paint.rgb_at(s.p)[0]), "{paint:?}");
            }
        }
    }

    #[test]
    fn a_thin_shadow_gets_no_darker_than_its_pixels() {
        // The outline leaves the stroke a little too thin toward its end, so its paint
        // would have to be darker there than any pixel to make up for the lost cover.
        let pixels: Vec<_> = (0..20)
            .map(|y| {
                let level = 160. - 8. * y as f64;
                Pixel {
                    p: [0.5, y as f64 + 0.5],
                    flux: 0.4,
                    target: [level * 0.4; 3],
                    matte: [[0.; 3]; 2],
                    fold: (y % 2) as u8,
                    seen: [160. - 3. * y as f64; 3],
                    solid: false,
                    inner: false,
                }
            })
            .collect();
        for k in [2, 3] {
            let paint = material_model(&pixels, None, k).unwrap();
            for s in &pixels {
                assert!((102. ..=161.).contains(&paint.rgb_at(s.p)[0]), "{paint:?}");
            }
        }
    }

    #[test]
    fn a_thin_stroke_takes_no_hue_that_no_pixel_shows() {
        // The stroke runs from black to gray on green. No pixel holds more red than green, but
        // the outline leaves the gray end too thin, so its paint would have to be purple.
        let pixels: Vec<_> = (0..20)
            .map(|y| {
                let level = 6. * f64::from(y);
                Pixel {
                    p: [0.5, f64::from(y) + 0.5],
                    flux: 0.4,
                    target: [level, 0.5 * level, level].map(|v| 0.4 * v),
                    matte: [[0.; 3]; 2],
                    fold: (y % 2) as u8,
                    seen: [level, 1.2 * level, level],
                    solid: false,
                    inner: false,
                }
            })
            .collect();
        for k in [2, 3] {
            let paint = material_model(&pixels, None, k).unwrap();
            for s in &pixels {
                let [r, g, _] = paint.rgb_at(s.p);
                assert!(r - g <= 4., "{paint:?}");
            }
        }
    }

    #[test]
    fn a_thin_stroke_keeps_the_ramp_its_partial_pixels_show() {
        // Only the top four pixels of the middle column are solid. The ramp runs on
        // through the half-covered pixels, which hold most of the evidence.
        let pixels: Vec<_> = (0..3 * 12)
            .map(|i| {
                let (x, y) = (i % 3, i / 3);
                let solid = x == 1 && y < 4;
                let flux = if solid { 1. } else { 0.5 };
                Pixel {
                    p: [x as f64 + 0.5, y as f64 + 0.5],
                    flux,
                    target: [(40. + 10. * y as f64) * flux; 3],
                    matte: [[0.; 3]; 2],
                    fold: ((x + y) % 2) as u8,
                    seen: [40. + 10. * y as f64; 3],
                    solid,
                    inner: false,
                }
            })
            .collect();
        let paint = material_model(&pixels, None, 2).unwrap();
        assert!((paint.rgb_at([1.5, 11.5])[0] - 150.).abs() < 2., "{paint:?}");
    }

    /// A line that covers almost all of two pixel columns, below a red bar with a
    /// barb on either side of its first row.
    fn paint_of_a_line_below_a_bar(line: impl Fn(usize) -> [f64; 3]) -> Option<RegionPaint> {
        let (w, h) = (8, 44);
        let (dark, red) = ([44., 29., 25.], [255., 0., 0.]);
        let mut areas = vec![Vec::new(); 3];
        let mut bgra = Vec::new();
        for i in 0..w * h {
            let (x, y) = (i % w, i / w);
            let on_line = y >= 4 && (3..=4).contains(&x);
            let color = if y < 4 || (y == 4 && (x == 2 || x == 5)) {
                areas[2].push((i, 1.));
                red
            } else if on_line {
                areas[0].push((i, 0.02));
                areas[1].push((i, 0.98));
                [0, 1, 2].map(|k| 0.02 * dark[k] + 0.98 * line(y - 4)[k])
            } else {
                areas[0].push((i, 1.));
                dark
            };
            bgra.extend([color[2], color[1], color[0], 255.].map(|v: f64| v.round_ties_even() as u8));
        }
        let im = OwnedImage { width: w, height: h, bgra };
        let mut paints = RegionPaints::new();
        fit_materials(&im, &areas, &[[25, 29, 44, 255], [73, 95, 135, 255], [0, 0, 255, 255]], &mut paints, false, None);
        paints.remove(&1)
    }

    #[test]
    fn a_thin_line_takes_no_color_from_what_it_touches() {
        // Only the two rows beside the bar hold some of its red.
        assert!(paint_of_a_line_below_a_bar(|y| [[240., 20., 15.], [200., 50., 35.], [135., 95., 73.]][y.min(2)]).is_none());
        // A line that fades over its whole length keeps its ramp.
        let fade = |y: usize| [235. - 4. * y as f64, 160. - 2. * y as f64, 73.];
        let paint = paint_of_a_line_below_a_bar(fade).unwrap();
        assert!(paint.rgb_at([4., 4.5])[0] - paint.rgb_at([4., 43.5])[0] > 120., "{paint:?}");
    }

    #[test]
    fn a_sliver_of_a_pixel_does_not_end_a_ramp() {
        // The outline of a dark strip reaches a little into the next column. The strip is right
        // to be darker on the left, but the green in that column belongs to a neighbor.
        let pixels: Vec<_> = (0..3 * 12)
            .map(|i| {
                let (x, y) = (i % 3, i / 3);
                let flux = [0.6, 1., 0.05][x];
                let color = [[100.; 3], [150.; 3], [0., 250., 0.]][x];
                Pixel {
                    p: [x as f64 + 0.5, y as f64 + 0.5],
                    flux,
                    target: color.map(|v| v * flux),
                    matte: [[0.; 3]; 2],
                    fold: ((x + y) % 2) as u8,
                    seen: color,
                    solid: false,
                    inner: false,
                }
            })
            .collect();
        for k in [2, 3] {
            let Some(paint) = material_model(&pixels, None, k) else { continue };
            for x in [0., 1., 2., 3.] {
                let [r, g, _] = paint.rgb_at([x, 6.]);
                assert!((r - g).abs() < 4., "{paint:?}");
            }
        }
    }
    #[test]
    fn a_slanted_highlight_keeps_its_ramp() {
        // Two pixels wide at 45 degrees, bright on one side and dark on the other.
        let (w, h) = (20, 20);
        let mut areas = vec![Vec::new(); 2];
        let mut bgra = Vec::new();
        for i in 0..w * h {
            let across = i % w + i / w;
            let on_line = (18..=20).contains(&across);
            areas[usize::from(on_line)].push((i, 1.));
            let value = if on_line { [240, 180, 120][across - 18] } else { 30 };
            bgra.extend([value, value, value, 255]);
        }
        let im = OwnedImage { width: w, height: h, bgra };
        let mut paints = RegionPaints::new();
        fit_materials(&im, &areas, &[[30, 30, 30, 255], [180, 180, 180, 255]], &mut paints, false, None);
        let paint = paints.get(&1).unwrap();
        assert!(paint.rgb_at([9.5, 9.5])[0] - paint.rgb_at([10.5, 10.5])[0] > 100., "{paint:?}");
    }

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
                    seen: [value; 3],
                    solid: flux == 1.,
                    inner: false,
                });
            }
        }
        for fold in [0, 1] {
            let p = material_model(&pixels, Some((fold, [1., 0.])), 3).unwrap();
            assert!(!p.middle.is_empty());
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
/// The premultiplied color with the least loss, each channel within its `limits`. No limit of a
/// color may start above that of alpha.
fn joint_material(
    alpha: &ByteLoss,
    black: &[ByteLoss; 3],
    white: &[ByteLoss; 3],
    old: [u8; 4],
    limits: [[u8; 2]; 4],
) -> [u8; 4] {
    let mut minimum = 0.;
    let mut optimum = old;
    let limits = limits.map(|l| l.map(usize::from));
    let mut colors: [usize; 3] = std::array::from_fn(|k| limits[k][0]);
    for a in limits[3][0]..=limits[3][1] {
        let mut change = alpha.bins[a] - alpha.bins[old[3] as usize];
        for k in 0..3 {
            let loss = |p: usize| black[k].bins[p] + white[k].bins[255 + p - a];
            // Moving alpha up by one shifts only the white-channel loss one
            // place right. The leftmost minimizer can move only to the right.
            while colors[k] < a.min(limits[k][1]) && loss(colors[k] + 1) < loss(colors[k]) {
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
    let fitted: Vec<_> = g.regions.iter().map(|r| r.bgra).collect();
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
        for ((r, area), fitted) in g.regions.iter_mut().zip(areas).zip(&fitted) {
            // Where no pixel is mostly this region, a small error in its outline
            // looks like a large one in its color. Keep the color it was fitted with.
            if !area.iter().any(|&(_, c)| c >= 0.5) {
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
            // A thin region covers its pixels in part, and a small error in its outline then asks
            // for a color that is nowhere in the drawing. Look only among those its pixels show.
            let shown = std::array::from_fn(|k| {
                area.iter().fold([255, 0], |[lo, hi], &(i, _)| {
                    let v = im.bgra[4 * i + k];
                    [v.min(lo), v.max(hi)]
                })
            });
            let limited = joint_material(&alpha, &black, &white, old, shown);
            if limited == old {
                continue;
            }
            // As in `material_model`, limiting each channel on its own must not bring in a hue that
            // is neither shown nor asked for. Go only as far from the old color as that allows.
            let asked = joint_material(&alpha, &black, &white, old, [[0, 255]; 4]);
            let differences = |c: &[u8]| [(0, 1), (1, 2), (2, 0)].map(|(j, k)| f64::from(c[j]) - f64::from(c[k]));
            let [from, to, asked, first] = [&old, &limited, &asked, fitted].map(|c| differences(c));
            let share = (0..3).fold(1_f64, |share, j| {
                let (lo, hi) = area.iter().map(|&(i, _)| differences(&im.bgra[4 * i..4 * i + 4])[j])
                    .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), d| (lo.min(d), hi.max(d)));
                let step = to[j] - from[j];
                // Allow one level of rounding in each channel.
                let room = if step > 0. {
                    hi.min(asked[j].max(first[j])) + 2. - from[j]
                } else {
                    from[j] - lo.max(asked[j].min(first[j])) + 2.
                };
                share.min(room.max(0.) / step.abs().max(f64::MIN_POSITIVE))
            });
            let after: [u8; 4] = std::array::from_fn(|k| {
                let (old, limited) = (f64::from(old[k]), f64::from(limited[k]));
                (old + share * (limited - old)).round_ties_even() as u8
            });
            // Rounding can undo a small gain, and the loop ends only if every change is one.
            let loss = |c: [u8; 4]| {
                let [p @ .., a] = c.map(usize::from);
                alpha.bins[a] + (0..3).map(|k| black[k].bins[p[k]] + white[k].bins[255 + p[k] - a]).sum::<f64>()
            };
            if loss(after) >= loss(old) - 1e-9 {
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
    /// A mark on dark ground, next to a clear pixel that makes this an image with transparency.
    /// Returns its color after the correction, for the share of each pixel that it covers in the
    /// drawing and the colors that the image has there.
    fn corrected(mark: [u8; 4], pixels: &[(f32, [u8; 4])]) -> [u8; 4] {
        let region = |bgra| crate::contour_fitting::FitRegion {
            bgra, pixel_count: 1, color_index: 0, parent: -1, contour: vec![], boundary: vec![], edges: vec![],
        };
        let mut g = FittedGeometry {
            layers: None, cubic_storage_slots: 0, cubics: vec![], nodes: vec![],
            regions: vec![region(GROUND), region(mark)],
        };
        let mut bgra = [GROUND, GROUND].concat();
        let mut areas = [vec![(0, 1.), (1, 1.)], vec![]];
        for (i, &(covered, color)) in (2..).zip(pixels) {
            bgra.extend(color);
            areas[0].push((i, 1. - covered));
            areas[1].push((i, covered));
        }
        bgra.extend([0; 4]);
        let im = OwnedImage { width: bgra.len() / 4, height: 1, bgra };
        calibrate_coverage(&im, &mut g, &areas);
        assert_eq!(g.regions[0].bgra, GROUND);
        g.regions[1].bgra
    }
    #[test]
    fn a_thick_spot_does_not_shade_the_thin_lines_that_leave_it() {
        const W: usize = 96;
        let spot = |x: usize, y: usize| (8..24).contains(&x) && y < 16;
        let shaded = |lines: bool| {
            let (mut bgra, mut seg) = (vec![], vec![]);
            for i in 0..W * W {
                let (x, y) = (i % W, i / W);
                let ink = spot(x, y) || lines && y % 16 < 2;
                seg.push(i32::from(ink));
                bgra.extend(match (ink, spot(x, y)) {
                    (false, _) => [2, 193, 234, 255],
                    (_, true) => [1, 100 + 4 * x as u8, 100 + 5 * x as u8, 255],
                    _ => [0, 60, 70, 255],
                });
            }
            let region = |bgra| crate::contour_fitting::FitRegion {
                bgra, pixel_count: 1, color_index: 0, parent: -1, contour: vec![], boundary: vec![], edges: vec![],
            };
            let g = FittedGeometry {
                layers: None, cubic_storage_slots: 0, cubics: vec![], nodes: vec![],
                regions: vec![region([2, 193, 234, 255]), region([0, 95, 115, 255])],
            };
            fit(&OwnedImage { width: W, height: W, bgra }, &seg, &g, false).iter().any(|(r, _)| *r == 1)
        };
        assert!(shaded(false));
        assert!(!shaded(true));
    }
    const GROUND: [u8; 4] = [100, 70, 0, 255];
    const MARK: [u8; 4] = [250, 180, 80, 255];
    fn mix(covered: f64, color: [u8; 4]) -> [u8; 4] {
        std::array::from_fn(|k| {
            let [ground, color] = [GROUND, color].map(|c| f64::from(c[k]));
            (ground + (color - ground) * covered).round() as u8
        })
    }
    #[test]
    fn a_speck_keeps_its_color_and_a_wider_mark_is_corrected() {
        // The image has the mark slightly lighter than the drawing.
        let lighter = [255, 192, 92, 255];
        assert_eq!(corrected(MARK, &[(0.15, mix(0.15, lighter))]), MARK);
        assert_eq!(corrected(MARK, &[(0.5, mix(0.5, lighter)), (1., lighter), (0.8, mix(0.8, lighter))]), lighter);
    }
    #[test]
    fn a_thin_mark_takes_no_color_that_no_pixel_shows() {
        // The outline is a little too narrow, so the drawing shows too much of the ground. A mark
        // of a color far beyond its own would make up for that.
        let pixels = [0.6, 0.8, 0.7].map(|covered| (covered as f32, mix(covered + 0.1, MARK)));
        let after = corrected(mix(0.8, MARK), &pixels);
        for k in 0..4 {
            let shown = pixels.map(|(_, color)| color[k]);
            assert!(shown.iter().min() <= Some(&after[k]) && Some(&after[k]) <= shown.iter().max(), "{after:?}");
        }
    }
    #[test]
    fn a_gray_mark_that_should_be_darker_does_not_turn_green() {
        // The mark needs a darker gray. Its pixels show dark blue and red but no dark green.
        let [gray, dark] = [[150, 150, 150, 255], [60, 119, 60, 255]];
        let after = corrected(gray, &[(0.6, [60, 119, 60, 255]), (0.6, [100, 119, 100, 255]), (0.6, dark), (0.6, [150, 150, 150, 255])]);
        assert_ne!(after, gray);
        assert!(after[1] <= after[0] + 6 && after[1] <= after[2] + 6, "{after:?}");
    }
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
        let picked = joint_material(&a, &b, &w, [0; 4], [[0, 255]; 4]);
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
