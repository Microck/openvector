//! Infer a paint's progression through color space before locating its edges.
//! A shade is a position on that progression. In partial cells we also
//! measure coverage between the exposed paints, independently of position.
use crate::{curve_coverage::PATH_UNITS, image_resize::OwnedImage};
use std::collections::HashMap;

pub(super) type Color = [f64; 3];
// Half a coordinate unit across a full-contrast edge, in byte values.
const BINS: usize = 2 * PATH_UNITS as usize;
pub(super) const STEP: f64 = 256. / BINS as f64;
// Smallest square with samples along both axes.
const CELL: usize = 2 * 2;

pub(super) struct Field {
    pub palette: Vec<Color>,
    pub tone: Vec<f64>,
    pub coverage: Vec<f64>,
}

pub(super) fn color(px: &[u8]) -> Color {
    [px[0] as f64, px[1] as f64, px[2] as f64]
}
pub(super) fn sub(a: Color, b: Color) -> Color {
    std::array::from_fn(|i| a[i] - b[i])
}
pub(super) fn dot(a: Color, b: Color) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn sq(a: Color) -> f64 {
    dot(a, a)
}
pub(super) fn project(p: Color, a: Color, b: Color) -> (f64, f64) {
    let u = sub(p, a);
    let v = sub(b, a);
    let t = (dot(u, v) / sq(v).max(f64::EPSILON)).clamp(0., 1.);
    (sq(std::array::from_fn(|i| u[i] - t * v[i])), t)
}

fn cell(&[b, g, r, _]: &[u8; 4]) -> usize {
    let [u, v, w] = [b, g, r].map(|x| usize::from(x) * BINS / 256);
    (u * BINS + v) * BINS + w
}
// A single row can be made entirely of partial edge samples. Report the
// last pixel of each 2x2 square contained in one opaque color cell.
fn interiors(image: &OwnedImage) -> impl Iterator<Item = (usize, usize)> + '_ {
    let w = image.width;
    let mut previous = vec![usize::MAX; w];
    let mut diagonal = usize::MAX;
    image.bgra.as_chunks::<4>().0.iter().enumerate().filter_map(move |(i, p)| {
        let x = i % w;
        let b = if p[3] == 255 { cell(p) } else { usize::MAX };
        let interior = x > 0 && b != usize::MAX && b == diagonal && b == previous[x] && b == previous[x - 1];
        diagonal = std::mem::replace(&mut previous[x], b);
        interior.then_some((i, b))
    })
}

/// A monotone ramp can visit at most three sets of bin boundaries.
pub(super) fn simple_colors(image: &OwnedImage) -> bool {
    let mut seen = vec![false; BINS.pow(3)];
    let mut count = 0;
    interiors(image).all(|(_, b)| {
        if !seen[b] {
            seen[b] = true;
            count += 1;
        }
        count <= 2 * (1 + 3 * (BINS - 1))
    })
}

pub(super) fn supported(image: &OwnedImage) -> bool {
    use super::illumination::{BEND, COEFFICIENTS};
    let (w, h) = (image.width, image.height);
    let px = |i: usize| &image.bgra[4 * i..4 * i + 4];
    // The local lighting model currently needs two opaque pigments.
    if image.bgra.as_chunks::<4>().0.iter().any(|p| p[3] != 255) {
        return false;
    }
    // A partially covered edge can change smoothly along its tangent. An
    // exposed paint also has to continue across it. Test all directions,
    // including the mixed derivative (a saddle passes both axial tests).
    let mut smooth = vec![false; w * h];
    let mut slope = vec![false; w * h];
    for y in 1..h.saturating_sub(1) {
        'sample: for x in 1..w.saturating_sub(1) {
            let i = y * w + x;
            let mut rising = false;
            for k in 0..3 {
                let at = |j| i32::from(px(j)[k]);
                let p = at(i);
                for step in [1, w, w + 1, w - 1] {
                    let a = p - at(i - step);
                    let b = at(i + step) - p;
                    if (a - b).abs() > BEND as i32 {
                        continue 'sample;
                    }
                    if step == 1 || step == w {
                        rising |= a * b > 0;
                    }
                }
                let mixed = at(i - w - 1) + at(i + w + 1) - at(i - w + 1) - at(i + w - 1);
                if mixed.abs() > BEND as i32 {
                    continue 'sample;
                }
            }
            smooth[i] = true;
            slope[i] = rising;
        }
    }
    // A derivative is an interior measurement only if its whole stencil
    // is smooth. Both spatial folds must observe the same connected paint.
    for (i, s) in slope.iter_mut().enumerate() {
        if *s {
            *s = super::tones::adjacent(i, w, w * h).all(|j| smooth[j]);
        }
    }
    super::illumination::components(&slope, w).iter().any(|area| {
        let mut evidence = [0; 2];
        for &i in area {
            match crate::region_gradient::spatial_fold(i % w, i / w) {
                0 | 1 => evidence[0] += 1,
                2 => evidence[1] += 1,
                _ => {}
            }
        }
        evidence.into_iter().all(|n| n >= COEFFICIENTS)
    })
}

fn clusters(hist: &[usize]) -> Vec<usize> {
    let mut ids = vec![0; hist.len()];
    let mut n = 0;
    let mut stack = Vec::new();
    for index in 0..hist.len() {
        if hist[index] < CELL || ids[index] != 0 {
            continue;
        }
        n += 1;
        ids[index] = n;
        stack.push(index);
        while let Some(i) = stack.pop() {
            let near = |k: usize| k.saturating_sub(1)..=(k + 1).min(BINS - 1);
            for u in near(i / (BINS * BINS)) {
                for v in near(i / BINS % BINS) {
                    for w in near(i % BINS) {
                        let j = (u * BINS + v) * BINS + w;
                        if hist[j] >= CELL && ids[j] == 0 {
                            ids[j] = n;
                            stack.push(j);
                        }
                    }
                }
            }
        }
    }
    ids
}

fn progression(pixels: &[Color]) -> Vec<Color> {
    // Order colors by signed channel displacement. Unlike a single channel
    // this stays ordered when one of the pigments reaches saturation.
    let mut mean = [0.; 3];
    for p in pixels {
        for j in 0..3 {
            mean[j] += p[j] / pixels.len() as f64;
        }
    }
    let mut cov = [[0.; 3]; 3];
    for &p in pixels {
        let d = sub(p, mean);
        for i in 0..3 {
            for k in 0..3 {
                cov[i][k] += d[i] * d[k];
            }
        }
    }
    let k = (0..3).max_by(|&i, &j| cov[i][i].total_cmp(&cov[j][j])).unwrap();
    let dir = cov[k].map(|x| if x == 0. { 0. } else { x.signum() });
    let norm = sq(dir).max(1.);
    let mut bins = vec![Vec::<Color>::new(); 256];
    for &p in pixels {
        let index = (0..3).map(|i| if dir[i] < 0. { 255. - p[i] } else { dir[i] * p[i] }).sum::<f64>() / norm;
        bins[index.round() as usize].push(p);
    }
    bins.into_iter()
        .filter(|v| !v.is_empty())
        .map(|mut v| {
            let mid = v.len() / 2;
            std::array::from_fn(|i| {
                v.select_nth_unstable_by(mid, |a, b| a[i].total_cmp(&b[i]));
                v[mid][i]
            })
        })
        .collect()
}

// A sample and its fitted endpoint can each round by half a byte per channel.
const AXIS_ERROR: f64 = 3.;

// Isolate a straight, well-sampled color ramp even if its end touches
// another family in the histogram. Infer the two anchors from the source.
fn main_axis(image: &OwnedImage, hist: &[usize], sum: &[Color], mean_variance: f64) -> Option<[Color; 2]> {
    let dominant = (0..hist.len()).max_by_key(|&i| hist[i])?;
    let centroid = |i: usize| sum[i].map(|t| t / hist[i] as f64);
    let a = centroid(dominant);
    let score = |i: usize| hist[i] as f64 * sq(sub(centroid(i), a));
    let j = (0..hist.len()).filter(|&i| hist[i] >= CELL).max_by(|&i, &j| score(i).total_cmp(&score(j)))?;
    let b = centroid(j);
    let channel = (0..3).max_by(|&i, &j| (a[i] - b[i]).abs().total_cmp(&(a[j] - b[j]).abs()))?;
    let extent = (a[channel] - b[channel]).abs();
    if extent < STEP {
        return None;
    }
    // A frequent anchor can lie in the middle of the ramp. Measure the
    // unbounded line first, then clip to the range exposed by the pixels.
    let axis = sub(b, a);
    let position = |p| dot(sub(p, a), axis) / sq(axis);
    let at = |t: f64| std::array::from_fn(|j| a[j] + axis[j] * t);
    let mut low: f64 = 0.;
    let mut high: f64 = 1.;
    let mut support = vec![0; extent.round() as usize + 1];
    for px in image.bgra.as_chunks::<4>().0 {
        let p = color(px);
        let t = position(p);
        if sq(sub(p, at(t))) <= AXIS_ERROR {
            low = low.min(t);
            high = high.max(t);
            support[(extent * t.clamp(0., 1.)).round() as usize] += 1;
        }
    }
    if !support.windows(STEP as usize).all(|s| s.iter().any(|&v| v >= CELL)) {
        return None;
    }
    // A bend can leave a well-sampled straight part in one ramp. A second
    // paint needs two incompatible colors at the same measured position.
    // The sample and axis have disjoint rounding bounds at twice the radius.
    // The axis averages many blocks, but the sample shares one JPEG mean.
    // A half step squared is three times the rounding variance. Budget
    // that for each of the three colors before splitting the ramp.
    let second_paint = 4. * AXIS_ERROR + 9. * mean_variance;
    let mut evidence = [[false; 2]; 256];
    let w = image.width;
    let pixels = image.bgra.as_chunks::<4>().0;
    let fork = interiors(image).any(|(i, _)| {
        let p = std::array::from_fn(|k| {
            [i, i - 1, i - w, i - w - 1].into_iter().map(|j| f64::from(pixels[j][k])).sum::<f64>() / 4.
        });
        let q = at(position(p));
        let error = sq(sub(p, q));
        let k = q[channel].round();
        if !(0.0..=255.).contains(&k) {
            return false;
        }
        let seen = &mut evidence[k as usize];
        seen[0] |= error <= AXIS_ERROR;
        seen[1] |= error > second_paint;
        seen[0] && seen[1]
    });
    fork.then_some([at(low), at(high)])
}

fn palettes(image: &OwnedImage, mean_variance: f64) -> Option<Vec<Vec<Color>>> {
    let mut hist = vec![0; BINS.pow(3)];
    let mut sum = vec![[0.; 3]; hist.len()];
    for px in image.bgra.as_chunks::<4>().0 {
        if px[3] != 255 {
            return None;
        }
        let bin = cell(px);
        hist[bin] += 1;
        for i in 0..3 {
            sum[bin][i] += f64::from(px[i]);
        }
    }
    let axis = main_axis(image, &hist, &sum, mean_variance);
    drop(sum);
    let direct = |p| axis.is_some_and(|[a, b]| project(p, a, b).0 <= AXIS_ERROR);
    let mut line = Vec::new();
    if axis.is_some() {
        for px in image.bgra.as_chunks::<4>().0 {
            let p = color(px);
            if direct(p) {
                hist[cell(px)] -= 1;
                line.push(p);
            }
        }
    }
    let labels = clusters(&hist);
    let mut groups = vec![Vec::new(); 1 + *labels.iter().max()?];
    groups[0] = line;
    for px in image.bgra.as_chunks::<4>().0 {
        let p = color(px);
        let i = labels[cell(px)];
        if i != 0 && !direct(p) {
            groups[i].push(p);
        }
    }
    groups.retain(|v| !v.is_empty());
    groups.sort_by_key(|v| std::cmp::Reverse(v.len()));
    let mut colors: Vec<_> = groups.iter().take(2).map(|v| progression(v)).collect();
    if !colors.iter().any(|v| v.len() > 2) {
        return None;
    }
    // Endpoints represented only by a few stray colors may be the mixed rim.
    // The following measurement still has to explain those pixels.
    if colors.len() > 1 && groups[1].len() < CELL * colors[1].len() {
        colors.pop();
    }
    Some(colors)
}

#[derive(Clone, Copy)]
struct Sample {
    color: Color,
    index: [usize; 2],
    loss: [f64; 2],
}
impl Sample {
    fn new(c: Color, palette: &[Vec<Color>]) -> Self {
        let mut sample = Self { color: c, index: [0; 2], loss: [f64::INFINITY; 2] };
        for (i, p) in palette.iter().enumerate() {
            for (j, &q) in p.iter().enumerate() {
                let d = sq(sub(c, q));
                if d < sample.loss[i] {
                    sample.loss[i] = d;
                    sample.index[i] = j;
                }
            }
        }
        sample
    }
    fn best(self) -> usize {
        usize::from(self.loss[1] < self.loss[0])
    }
}

pub(super) fn separate(image: &OwnedImage, mean_variance: f64) -> Option<Vec<Field>> {
    let colors = palettes(image, mean_variance)?;
    let (w, h) = (image.width, image.height);
    // Fit each distinct RGB triplet once and store its index per pixel.
    let mut lookup = HashMap::new();
    let mut samples = Vec::new();
    let pixels = image.bgra.as_chunks::<4>().0;
    let mut ids = Vec::with_capacity(pixels.len());
    for run in pixels.chunk_by(|x, y| x == y) {
        let px = &run[0];
        let id = *lookup.entry(*px).or_insert_with(|| {
            let id = samples.len();
            samples.push(Sample::new(color(px), &colors));
            id
        });
        ids.resize(ids.len() + run.len(), id);
    }
    let fields = || (0..colors.len()).map(|_| Vec::with_capacity(ids.len())).collect::<Vec<_>>();
    let mut tone = fields();
    let mut mask = fields();
    let mut residual = [(0., 0usize); 3];
    let square = STEP * STEP;
    for (i, &id) in ids.iter().enumerate() {
        let sample = samples[id];
        let mut index = sample.index;
        let best = sample.best();
        let mut alpha = best as f64;
        let mut error = sample.loss[best];
        if colors.len() == 2 && error > square {
            let (x, y) = (i % w, i / w);
            let mut seen = [usize::MAX; 9];
            let mut n = 0;
            for v in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                for u in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                    let adj = samples[ids[v * w + u]];
                    if adj.loss[0] > square || seen[..n].contains(&adj.index[0]) {
                        continue;
                    }
                    seen[n] = adj.index[0];
                    n += 1;
                    let a = colors[0][adj.index[0]];
                    for (k, &b) in colors[1].iter().enumerate() {
                        let (cost, t) = project(sample.color, a, b);
                        if cost < error {
                            index = [adj.index[0], k];
                            alpha = t;
                            error = cost;
                        }
                    }
                }
            }
        }
        // A wide flat margin says nothing about whether the edge colors
        // fit. Budget quantization error separately on each exposed
        // progression and on the mixtures along their common boundary.
        let group = if alpha == 0. {
            0
        } else if alpha == 1. {
            1
        } else {
            2
        };
        residual[group].0 += error;
        residual[group].1 += 1;
        // Even counting all unvisited pixels as exact matches cannot
        // repair a group that already exceeds its largest possible budget.
        let (cost, count) = residual[group];
        if cost > square / 12. * (count + (ids.len() - i - 1)) as f64 {
            return None;
        }
        for (k, weight) in [1. - alpha, alpha].into_iter().enumerate().take(colors.len()) {
            tone[k].push(index[k] as f64);
            mask[k].push(weight);
        }
    }
    if residual.iter().any(|&(cost, n)| cost > square / 12. * n as f64) {
        return None;
    }
    Some(
        colors
            .into_iter()
            .zip(tone)
            .zip(mask)
            .map(|((palette, tone), coverage)| Field { palette, tone, coverage })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn picture(width: usize, f: impl Fn(usize, usize) -> [u8; 3]) -> OwnedImage {
        OwnedImage {
            width,
            height: width,
            bgra: (0..width * width)
                .flat_map(|i| {
                    let [b, g, r] = f(i % width, i / width);
                    [b, g, r, 255]
                })
                .collect(),
        }
    }
    #[test]
    fn only_a_measured_shaded_ramp_can_propose_a_surface() {
        let ramp = picture(48, |x, y| {
            let v = (20 + x * 2 + y) as u8;
            [v, v, v]
        });
        assert!(supported(&ramp));
        let flat = picture(48, |x, _| [if x <= 10 { 255 } else { 0 }; 3]);
        assert!(!supported(&flat));
        let mut cut = ramp;
        cut.bgra[3] = 0;
        assert!(!supported(&cut));
    }

    #[test]
    fn two_tone_paths_cannot_cover_a_color_volume() {
        let tiles = picture(96, |x, y| [(x / 4 * 8) as u8, (y / 4 * 8) as u8, 16]);
        assert!(!supported(&tiles));
    }

    #[test]
    fn a_tinted_gradient_stays_one_material() {
        let src = picture(48, |x, y| {
            let a = (x + y) as u8;
            [a, 20 + a, 125 + a]
        });
        let fields = separate(&src, 0.).unwrap();
        assert_eq!(fields.len(), 1);
        assert!(fields[0].palette.len() > 1);
    }
    #[test]
    fn measure_tints_and_the_coverage_between_them() {
        let src = picture(48, |x, y| {
            let v = 50 + y as u8;
            let a = [v, v, v];
            let b = [5, v + 90, v + 140];
            match x {
                0..=19 => a,
                20 => std::array::from_fn(|i| ((u16::from(b[i]) + u16::from(a[i]) * 3) / 4) as u8),
                _ => b,
            }
        });
        let fields = separate(&src, 0.).unwrap();
        assert_eq!(fields.len(), 2);
        for y in 1..47 {
            let i = y * 48 + 20;
            let overlay = &fields[1].coverage;
            assert_eq!(overlay[i + 1] + overlay[i - 1], 1.);
            assert!(((overlay[i] - overlay[i - 1]).abs() - 0.25).abs() < 0.05);
        }
    }
    #[test]
    fn a_uniform_layer_has_no_tone_variation_to_explain() {
        assert!(separate(&picture(12, |_, _| [9, 15, 222]), 0.).is_none());
    }

    #[test]
    fn unrelated_edge_samples_are_not_a_continuous_paint() {
        // Each partially covered strip has an exact linear slope along one
        // direction. The neighboring rows identify it as an edge, not light.
        let strips = picture(48, |x, y| {
            let v = match y % 4 {
                0 => 0,
                2 => 255,
                _ => 40 + 3 * x as u8,
            };
            [v; 3]
        });
        assert!(!supported(&strips));
        let isolated = picture(48, |x, y| [if x % 8 < 6 && y % 8 < 6 { (3 * (x + y) / 2) as u8 } else { 0 }; 3]);
        assert!(!supported(&isolated));
    }

    #[test]
    fn extra_flat_area_cannot_hide_a_different_dye_along_a_join() {
        for width in [48, 96] {
            for coat in [false, true] {
                let src = picture(width, |x, y| {
                    let v = 48 + (y % 24) as u8;
                    let a = [v, v, v];
                    let b = [5, v + 90, v + 140];
                    match x.cmp(&(width / 2)) {
                        std::cmp::Ordering::Less => a,
                        std::cmp::Ordering::Greater => b,
                        std::cmp::Ordering::Equal => {
                            let mut c = std::array::from_fn(|i| ((u16::from(b[i]) + u16::from(a[i])) / 2) as u8);
                            if coat {
                                c[1] -= 8;
                                c[2] += 8;
                            }
                            c
                        }
                    }
                });
                assert_eq!(separate(&src, 0.).is_some(), !coat, "width {width}, extra dye {coat}");
            }
        }
    }
    #[test]
    fn a_bend_in_one_color_ramp_is_not_a_paint_boundary() {
        let ramp = |x: usize| {
            let v = 36 + x as u8;
            [v, v, v - x.saturating_sub(32) as u8 / 16]
        };
        let mut src = picture(160, |x, _| ramp(x));
        assert_eq!(separate(&src, 0.).unwrap().len(), 1);
        // An isolated pixel cannot establish a second progression either.
        src.bgra[0..3].copy_from_slice(&[50, 80, 110]);
        assert_eq!(separate(&src, 0.).unwrap().len(), 1);
    }

    #[test]
    fn a_tint_that_forks_from_a_gray_ramp_is_a_separate_paint() {
        let src = picture(96, |x, y| {
            let v = 64 + x as u8;
            if y < 48 { [v; 3] } else { [v, v, v - x as u8 / 2] }
        });
        let fields = separate(&src, 0.).unwrap();
        assert_eq!(fields.len(), 2);
        let coverage = &fields[1].coverage;
        assert_ne!(coverage[80] > 0.5, coverage[80 + 64 * 96] > 0.5);
    }

    #[test]
    fn hue_that_wavers_with_jpeg_rounding_is_one_paint() {
        // A gray ramp with more blue in every fourth block, as rounded chroma leaves it.
        let paints = |tint: u8, mean_variance: f64| {
            let ramp = picture(96, |x, y| {
                let v = 64 + x as u8;
                [if x / 8 % 2 + y / 8 % 2 == 0 { v + tint } else { v }, v, v]
            });
            palettes(&ramp, mean_variance).unwrap().len()
        };
        assert_eq!(paints(8, 0.), 2, "exact bytes show a second paint");
        assert_eq!(paints(8, 4.), 1, "rounding explains the difference");
        assert_eq!(paints(24, 4.), 2, "a tint far above the rounding is real");
    }
}
