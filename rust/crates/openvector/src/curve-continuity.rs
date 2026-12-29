//! Draw each outline of a recovered JPEG as one smooth curve through its contacts.
//!
//! Shading splits a drawn shape into regions, and every seam between them that reaches the
//! outline cuts it. Fitted one by one, the short curves follow their own share of the JPEG
//! error, and the outline turns a little at each cut. Here the cuts are joined again:
//!
//! 1. At a contact, the two arms that are one outline go through. Other arms end there.
//! 2. A chain of arms gets the smoothest path the pixels allow, given how far off JPEG rounding
//!    puts an edge of its contrast.
//! 3. A knot stays a corner only if neither the smooth path nor a tighter bend explains it.
//! 4. Cubics are drawn along the path, with equal directions on both sides of every other knot.
use super::source_split::{SourceSplit, publish_splits};
use crate::contour_fitting::FittedGeometry;
use crate::vector_output::reverse_cubic_points;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet};

use super::source_model::{basis, flatten, mix, split_at};
use super::{Point, cubic_slots, sample, vector_length};
use std::sync::atomic::{AtomicBool, Ordering};

/// One boundary between two regions, a curve or a straight piece.
#[derive(Clone, Copy)]
pub(super) struct Piece {
    /// Position in `cubics`, or none for a straight piece.
    pub curve: Option<usize>,
    /// Nodes in the direction of the curve.
    pub ends: [usize; 2],
    /// Squared color step over the variance of its JPEG error. Zero has no visible edge.
    pub contrast: f64,
}

/// Pieces in order, each with whether it runs backwards, and whether the last meets the first.
struct Chain {
    parts: Vec<(usize, bool)>,
    closed: bool,
}

/// How far along an arm its direction is taken. Shorter chords mostly show pixel steps.
pub(super) const ARM: f64 = 4.;
/// Share of a pair's contrast that a bend costs it. At a drawn corner the two sides must still
/// beat a side and a faint seam that runs on in line with it.
const BENT: f64 = 0.5;
/// Largest wavelength that is smoothed for an edge whose error is as large as its contrast. Per
/// squared contrast the smoothing weighs `(REACH / 2 pi)^6`, so tenfold contrast halves it.
const REACH: f64 = 56.;
/// Spacing of the path's points.
const STEP: f64 = 0.5;
/// Loss of fit without a corner that noise does not explain. A corner frees four numbers, two slopes and two
/// curvatures, and chi-squared for four passes 13.3 once in a hundred.
const EVIDENCE: f64 = 14.;
/// Length over which misfit is summed, and by which a finding spreads.
const WINDOW: f64 = 8.;
/// Misfit over `WINDOW` that noise does not explain. Chi-squared for its eight pixels passes 20.1
/// once in a hundred. A lower bound loosens the scale on plain noise, and then corners go.
const MISFIT: f64 = 20.;
/// Reach of a local solve on either side of the place in question.
const NEAR: f64 = 32.;
/// Halvings of the scale that a bend may take in place of a corner. With more, a smooth curve
/// could pass for any corner.
const BEND: u8 = 2;
/// A corner's turn stands alone if the turn of its surroundings is the same within this factor.
const ALONE: f64 = 1.5;
/// Halvings of the scale that the pixels can ask for between corners.
const TIGHTEST: u8 = 4;
/// Smallest radius of a bend that may take the place of a corner. Anything tighter is a corner
/// that the samples or the first fit cut off.
const TIGHT: f64 = 3.;
/// Share of the way from the fitted curves to the boundary samples. Both come from the same pixels
/// with different faults: samples round thin tips, curves lean where a paint is not flat.
const SHARE: f64 = 0.25;
/// Length beside a corner where only the fitted curves count. The samples round it off.
const SHARP: f64 = 4.;
/// Turns at a knot below this are how the fitter writes a smooth knot.
const SMOOTH_KNOT: f64 = 0.02;
/// A drawn curve may leave its path by this much before it gets another knot.
const FOLLOW: f64 = 0.1;

fn far(a: Point, b: Point) -> f64 {
    vector_length(a[0] - b[0], a[1] - b[1])
}
/// Angle from one direction to another.
fn bend(a: Point, b: Point) -> f64 {
    libm::atan2(a[0] * b[1] - a[1] * b[0], a[0] * b[0] + a[1] * b[1])
}
/// The two arms that are one outline at a contact, if any two stand out. An arm is the root of
/// its contrast and the direction in which it leaves.
///
/// Contrast alone fails where an outline's own contrast changes: arms of 30 and 66 go on through
/// a seam of 54. Direction alone fails at a corner that a faint seam happens to leave straight.
/// So a pair counts by its weaker arm, with a penalty of up to half for the bend.
fn outline_through(arms: &[(f64, Point)]) -> Option<[usize; 2]> {
    if arms.len() == 2 {
        return Some([0, 1]);
    }
    let mut best: Option<(f64, [usize; 2])> = None;
    let mut second = f64::NEG_INFINITY;
    for i in 0..arms.len() {
        for j in i + 1..arms.len() {
            let ((p, a), (q, b)) = (arms[i], arms[j]);
            // Arms in line leave in opposite directions. Short vectors stand for unsure
            // directions: the less is known of the bend, the less it counts.
            let known = vector_length(a[0], a[1]) * vector_length(b[0], b[1]);
            let line = -(a[0] * b[0] + a[1] * b[1]).min(0.);
            let bent = if known > 0. { 1. - (line / known).powi(2) } else { 0. };
            // A soft step from none to all of it, halfway at 45 degrees.
            let score = p.min(q) * (1. - BENT * known * bent * bent * (3. - 2. * bent));
            match best {
                Some((top, _)) if score <= top => second = second.max(score),
                _ => {
                    second = best.map_or(second, |b| b.0);
                    best = Some((score, [i, j]));
                }
            }
        }
    }
    best.filter(|b| b.0 > second).map(|b| b.1)
}

/// The direction in which a piece leaves its end. A piece shorter than `ARM` gives a shorter
/// vector.
fn leaves(g: &FittedGeometry, piece: &Piece, end: usize) -> Point {
    let place = |n: usize| [g.nodes[n].x, g.nodes[n].y];
    let start = place(piece.ends[end]);
    let mut to = place(piece.ends[1 - end]);
    if let Some(c) = piece.curve {
        let (mut length, mut last) = (0., start);
        for k in 1..=24 {
            let t = f64::from(k) / 24.;
            to = sample(&g.cubics[c].points, if end == 0 { t } else { 1. - t });
            length += far(last, to);
            last = to;
            if length >= ARM {
                break;
            }
        }
    }
    let l = far(start, to).max(ARM);
    [(to[0] - start[0]) / l, (to[1] - start[1]) / l]
}

/// Join pieces into outlines through their contacts. A piece without contrast, or a ring of one
/// curve, is in no chain. Every other piece is in one.
fn chains(g: &FittedGeometry, pieces: &[Piece], flat: bool) -> Vec<Chain> {
    let mut met = vec![Vec::<(usize, usize)>::new(); g.nodes.len()];
    let joins = |p: &Piece| p.contrast > 0. && p.ends[0] != p.ends[1];
    for (i, p) in pieces.iter().enumerate().filter(|(_, p)| flat || joins(p)) {
        for end in 0..2 {
            met[p.ends[end]].push((i, end));
        }
    }
    let through: Vec<Option<[(usize, usize); 2]>> = met
        .iter()
        .map(|arms| {
            // Even a loop or an invisible edge pins a junction on flat artwork.
            if flat {
                let pair: [_; 2] = arms.as_slice().try_into().ok()?;
                return pair.iter().all(|&(i, _)| joins(&pieces[i])).then_some(pair);
            }
            if arms.len() < 2 {
                return None;
            }
            let seen: Vec<_> =
                arms.iter().map(|&(i, end)| (pieces[i].contrast.sqrt(), leaves(g, &pieces[i], end))).collect();
            outline_through(&seen).map(|pair| pair.map(|k| arms[k]))
        })
        .collect();
    let next = |i: usize, end: usize| {
        through[pieces[i].ends[end]].and_then(|[a, b]| {
            if a == (i, end) {
                Some(b)
            } else if b == (i, end) {
                Some(a)
            } else {
                None
            }
        })
    };
    let mut used = vec![false; pieces.len()];
    let mut found = Vec::new();
    for first in 0..pieces.len() {
        if used[first] || !joins(&pieces[first]) {
            continue;
        }
        // Walk back to where the outline starts, then forward.
        let (mut at, mut end, mut closed) = (first, 0, false);
        while let Some((i, e)) = next(at, end) {
            if i == first {
                closed = true;
                break;
            }
            (at, end) = (i, 1 - e);
        }
        if closed {
            (at, end) = (first, 0);
        }
        let mut parts = Vec::new();
        while !used[at] {
            used[at] = true;
            parts.push((at, end == 1));
            let Some(n) = next(at, 1 - end) else { break };
            (at, end) = n;
        }
        found.push(Chain { parts, closed });
    }
    found
}

/// All boundary samples between the ends of each curve, in the direction of the curve.
fn runs(g: &FittedGeometry) -> Vec<Vec<usize>> {
    let mut runs = vec![vec![]; g.cubic_storage_slots];
    for r in &g.regions {
        for e in r.edges.iter().filter(|e| e[1] != 0) {
            let run = &mut runs[e[0] as usize];
            if !run.is_empty() {
                continue;
            }
            let (n, first) = (r.contour.len(), e[5] as usize);
            let length = (e[6] as usize + n - first) % n;
            run.extend((1..length).map(|k| r.contour[(first + k) % n]));
            if e[1] == 2 {
                run.reverse();
            }
        }
    }
    runs
}

/// An outline as the pixels put it, by length along it.
struct Track {
    at: Vec<f64>,
    /// The fitted curves, moved by `SHARE` toward the boundary samples.
    mean: Vec<Point>,
    /// The fitted curves alone.
    drawn: Vec<Point>,
    weight: Vec<f64>,
    /// Knots with their nodes. An open outline has one more knot than pieces.
    knots: Vec<(f64, usize)>,
    /// Whether the fitted curves turn at each knot.
    turns: Vec<bool>,
    length: f64,
    closed: bool,
}

impl Track {
    fn new(g: &FittedGeometry, samples: &FittedGeometry, runs: &[Vec<usize>], pieces: &[Piece], chain: &Chain) -> Self {
        let mut t = Track {
            at: vec![],
            mean: vec![],
            drawn: vec![],
            weight: vec![],
            knots: vec![],
            turns: vec![],
            length: 0.,
            closed: chain.closed,
        };
        let place = |g: &FittedGeometry, n: usize| [g.nodes[n].x, g.nodes[n].y];
        let mut ways = Vec::new();
        for (part, &(i, back)) in chain.parts.iter().enumerate() {
            let piece = &pieces[i];
            let mut nodes = vec![piece.ends[0]];
            if let Some(c) = piece.curve {
                nodes.extend(&runs[g.cubics[c].index]);
            }
            nodes.push(piece.ends[1]);
            let line: Vec<Point> = match piece.curve {
                Some(c) => {
                    let p = &g.cubics[c].points;
                    let around: f64 = (0..3).map(|k| far([p[2 * k], p[2 * k + 1]], [p[2 * k + 2], p[2 * k + 3]])).sum();
                    let n = (around / STEP).ceil().max(4.) as usize;
                    (0..=n).map(|k| sample(p, k as f64 / n as f64)).collect()
                }
                None => piece.ends.map(|n| place(g, n)).to_vec(),
            };
            // How far each sample is from its place on the curve. Both run the same way, so the
            // search moves on. Samples can be many pixels apart, and the curve bends in between.
            let (mut k, last) = (0, nodes.len() - 1);
            let offsets: Vec<(usize, Point)> = nodes
                .iter()
                .enumerate()
                .map(|(j, &n)| {
                    let s = place(samples, n);
                    if j == last {
                        k = line.len() - 1;
                    } else if j > 0 {
                        while k + 1 < line.len() && far(line[k + 1], s) <= far(line[k], s) {
                            k += 1;
                        }
                    }
                    (k, [s[0] - line[k][0], s[1] - line[k][1]])
                })
                .collect();
            let mut next = 1;
            let mut points: Vec<[Point; 2]> = line
                .iter()
                .enumerate()
                .map(|(k, &c)| {
                    while next < last && offsets[next].0 < k {
                        next += 1;
                    }
                    let ((from, a), (to, b)) = (offsets[next - 1], offsets[next]);
                    let d = mix(
                        a,
                        b,
                        if to > from { (k.saturating_sub(from) as f64 / (to - from) as f64).min(1.) } else { 1. },
                    );
                    [[c[0] + SHARE * d[0], c[1] + SHARE * d[1]], c]
                })
                .collect();
            let way = |a: Point, b: Point| [b[0] - a[0], b[1] - a[1]];
            let mut ends = match piece.curve {
                Some(c) => {
                    let p = g.cubics[c].points;
                    let p = [0, 1, 2, 3].map(|k| [p[2 * k], p[2 * k + 1]]);
                    // A handle of no length leaves the direction to the next point.
                    let leave = [1, 2, 3].iter().map(|&k| way(p[0], p[k])).find(|d| vector_length(d[0], d[1]) > 1e-6);
                    let reach = [2, 1, 0].iter().map(|&k| way(p[k], p[3])).find(|d| vector_length(d[0], d[1]) > 1e-6);
                    [leave, reach].map(|d| d.unwrap_or([1., 0.]))
                }
                None => [way(line[0], line[1]); 2],
            };
            let mut nodes = piece.ends;
            if back {
                points.reverse();
                nodes.reverse();
                ends = [ends[1], ends[0]].map(|d| [-d[0], -d[1]]);
            }
            ways.push(ends);
            t.knots.push((t.length, nodes[0]));
            for [q, c] in points.into_iter().skip(usize::from(part > 0)) {
                if let Some(&last) = t.mean.last() {
                    t.length += far(q, last);
                }
                t.at.push(t.length);
                t.mean.push(q);
                t.drawn.push(c);
                // Never smoother than `REACH`, however faint the edge.
                t.weight.push(piece.contrast.max(1.));
            }
            if !chain.closed && part + 1 == chain.parts.len() {
                t.knots.push((t.length, nodes[1]));
            }
        }
        let n = ways.len();
        t.turns = (0..t.knots.len())
            .map(|k| {
                if !chain.closed && (k == 0 || k == n) {
                    return false;
                }
                let (a, b) = (ways[(k + n - 1) % n][1], ways[k % n][0]);
                bend(a, b).abs() > SMOOTH_KNOT
            })
            .collect();
        t
    }

    fn wrap(&self, s: f64) -> f64 {
        if self.closed { s.rem_euclid(self.length) } else { s.clamp(0., self.length) }
    }

    /// Place and weight at `s` of `points`, which is `mean` or a version of it.
    fn read(&self, points: &[Point], s: f64) -> (Point, f64) {
        let s = self.wrap(s);
        let i = self.at.partition_point(|&v| v <= s).clamp(1, self.at.len() - 1);
        let span = self.at[i] - self.at[i - 1];
        let f = if span > 0. { ((s - self.at[i - 1]) / span).clamp(0., 1.) } else { 0. };
        (mix(points[i - 1], points[i], f), self.weight[i])
    }

    /// Knots between two places with their numbers. A closed outline goes on past its ends.
    fn knots_in(&self, from: f64, to: f64) -> impl Iterator<Item = (f64, usize)> + '_ {
        let turns = if self.closed { -1..=1 } else { 0..=0 };
        turns.flat_map(move |turn| {
            let shift = f64::from(turn) * self.length;
            let first = self.knots.partition_point(|k| k.0 + shift <= from + 1e-6);
            self.knots[first..]
                .iter()
                .enumerate()
                .map(move |(i, k)| (k.0 + shift, first + i))
                .take_while(move |k| k.0 < to - 1e-6)
        })
    }
}

/// Evenly spaced samples along a smooth stretch between corners.
struct Stretch {
    from: f64,
    to: f64,
    points: Vec<Point>,
}

impl Stretch {
    // Moving just the corner rotates the tangent inferred from the first
    // three samples. Taper the shift to zero with zero slope at both ends.
    fn align_end(&mut self, start: bool, axis: usize, target: f64) {
        let last = self.points.len() - 1;
        let shift = target - self.points[if start { 0 } else { last }][axis];
        let count = last.min((WINDOW / STEP) as usize);
        for i in 0..count {
            let t = 1. - i as f64 / count as f64;
            self.points[if start { i } else { last - i }][axis] += shift * t * t * (3. - 2. * t);
        }
    }
}

struct Path(Vec<Stretch>);

impl Path {
    /// Place and unit direction at `s`, on the part after it or before it.
    fn read(&self, s: f64, after: bool) -> (Point, Point) {
        let i = self.0.partition_point(|r| if after { r.from <= s + 1e-9 } else { r.from < s - 1e-9 }).max(1) - 1;
        let Stretch { from, to, points: p } = &self.0[i];
        let x = ((s - from) / (to - from) * (p.len() - 1) as f64).clamp(0., (p.len() - 1) as f64);
        let unit = |d: Point| {
            let l = vector_length(d[0], d[1]).max(1e-12);
            [d[0] / l, d[1] / l]
        };
        if p.len() < 3 {
            return (mix(p[0], p[1], x), unit([p[1][0] - p[0][0], p[1][1] - p[0][1]]));
        }
        // The parabola through the three nearest points.
        let k = (x.round() as usize).clamp(1, p.len() - 2);
        let f = x - k as f64;
        let slope = [0, 1].map(|c| (p[k + 1][c] - p[k - 1][c]) / 2.);
        let bend = [0, 1].map(|c| p[k + 1][c] - 2. * p[k][c] + p[k - 1][c]);
        ([0, 1].map(|c| p[k][c] + f * slope[c] + f * f * bend[c] / 2.), unit([0, 1].map(|c| slope[c] + f * bend[c])))
    }
}

/// Uniform rounding over a pixel has variance 1/12. Allow the estimated
/// JPEG position error as well, but never more than half a pixel RMS.
fn departure(distance: f64, weight: f64, rounding: f64) -> f64 {
    distance * distance / (rounding * rounding / 12. + weight.recip().min(0.25))
}

/// Require both a small mean miss and a small worst miss. For n independent
/// unit normal errors the largest absolute value is about sqrt(2 log n).
fn supported(sum: f64, worst: f64, n: usize) -> bool {
    sum <= n as f64 && worst <= 2. * libm::log(n as f64)
}

/// Only a whole, single-turn outline can support an ellipse. Comparing
/// each sector on its own would mistake a corner for part of an oval.
fn oval(t: &Track, flat: bool) -> Option<Path> {
    if !t.closed || t.length < 24. {
        return None;
    }
    let n = (t.length / STEP).ceil() as usize;
    let h = t.length / n as f64;
    let mut pts: Vec<_> = (0..n).map(|k| t.read(&t.mean, h * k as f64).0).collect();
    let (center, [a, b, c]) = crate::paint_layers::ellipse(&pts)?;
    // A small polygon can fit within the pixel uncertainty of a circle.
    // Use the height cut off by a chord spanning a shallow corner as a
    // relative tolerance. The fitted radius can lie between sides and tips.
    let chord_height = 1. - libm::cos(super::SHALLOW_CORNER / 2.);
    let window = (WINDOW / STEP) as usize;
    let mut errors = Vec::with_capacity(if flat { n + window - 1 } else { 0 });
    let (mut sum, mut worst) = (0., 0_f64);
    for (i, p) in pts.iter_mut().enumerate() {
        let [x, y] = [p[0] - center[0], p[1] - center[1]];
        let s = x / a;
        let radius = vector_length(s, (y - b * s) / c);
        if flat && (radius - 1.).abs() > chord_height {
            return None;
        }
        let shift = vector_length(x, y) * (1. - 1. / radius);
        let weight = t.read(&t.mean, h * i as f64).1;
        let score = departure(shift, weight, 1.);
        if flat {
            errors.push(score * h);
            // A single point can miss by a pixel step. The flat coverage fit
            // already averages those steps, so only the raw share of the
            // samples contributes that rounding to a persistent error.
            sum += departure(shift, weight, SHARE);
        } else {
            sum += score;
        }
        worst = worst.max(score);
        *p = [center[0] + x / radius, center[1] + y / radius];
    }
    if !supported(sum, worst, n) {
        return None;
    }
    if flat {
        // A short straight side can disappear in the mean. Check every
        // stretch, including those that cross the first knot.
        errors.extend_from_within(..window - 1);
        if errors.windows(window).any(|w| w.iter().sum::<f64>() > MISFIT) {
            return None;
        }
    }
    pts.push(pts[0]);
    Some(Path(vec![Stretch { from: 0., to: t.length, points: pts }]))
}

/// If the samples support a straight side between two corners, keep its
/// direction all the way to both ends. Align both ends of a horizontal
/// or vertical side together before drawing the neighboring sides.
fn straighten(t: &Track, path: &mut Path, corners: &[bool]) {
    let places: Vec<_> = t.knots.iter().zip(corners).filter(|(_, keep)| **keep).map(|(k, _)| k.0).collect();
    if places.len() < 2 {
        return;
    }
    let mut sides = Vec::new();
    for (i, &a) in places.iter().enumerate() {
        let b = if let Some(&next) = places.get(i + 1) {
            next
        } else if t.closed {
            places[0] + t.length
        } else {
            break;
        };
        let count = (b - a).round() as usize;
        if count < 4 {
            continue;
        }
        let first = path.read(a, true).0;
        let last = path.read(t.wrap(b), false).0;
        let v = [last[0] - first[0], last[1] - first[1]];
        let len = far(first, last);
        if len < (b - a) * 0.95 {
            continue;
        }
        let (mut cost, mut worst, mut mean) = (0., 0_f64, [0.; 2]);
        for k in 0..count {
            let at = a + (b - a) * (k as f64 + 0.5) / count as f64;
            let (q, w) = t.read(&t.mean, at);
            let d = ((q[0] - first[0]) * v[1] - (q[1] - first[1]) * v[0]) / len;
            let s = departure(d, w, 1.);
            cost += s;
            worst = worst.max(s);
            for j in 0..2 {
                mean[j] += q[j] / count as f64;
            }
        }
        if !supported(cost, worst, count) {
            continue;
        }
        let axis = (0..2).find(|&j| v[j].abs() <= 0.9).map(|j| (j, mean[j]));
        sides.push((a, b, axis));
    }
    // A closed path has a short overlap on either side of the seam.
    // Look up only the spans at each endpoint, including those copies.
    let turns = if t.closed { -1..=1 } else { 0..=0 };
    for &(a, b, axis) in &sides {
        let Some((j, x)) = axis else { continue };
        for s in [a, b] {
            for turn in turns.clone() {
                let at = s + f64::from(turn) * t.length;
                let start = path.0.partition_point(|p| p.to < at - 1e-6);
                for part in path.0[start..].iter_mut().take_while(|p| p.from <= at + 1e-6) {
                    if (part.from - at).abs() < 1e-6 {
                        part.align_end(true, j, x);
                    }
                    if (part.to - at).abs() < 1e-6 {
                        part.align_end(false, j, x);
                    }
                }
            }
        }
    }
    for (a, b, _) in sides {
        let (x, y) = (path.read(a, true).0, path.read(t.wrap(b), false).0);
        for turn in turns.clone() {
            let lo = a + f64::from(turn) * t.length;
            let hi = b + f64::from(turn) * t.length;
            let start = path.0.partition_point(|p| p.from < lo - 1e-6);
            for part in path.0[start..].iter_mut().take_while(|p| p.to <= hi + 1e-6) {
                part.points = [part.from, part.to].map(|s| mix(x, y, (s - lo) / (b - a))).into();
            }
        }
    }
}

/// Minimize squared misfit plus the squared third derivative between `stops`, across which only
/// the place is shared. Returns the path and its cost. `halvings(s)` shortens the scale at `s`.
///
/// The third derivative leaves arcs and other steady bends alone, where the second would pull
/// them in. The system has three side bands, so a Cholesky factor takes linear time.
fn smooth(
    t: &Track,
    points: &[Point],
    stops: &[f64],
    pins: &[(f64, Point)],
    halvings: &dyn Fn(f64) -> u8,
) -> (Path, f64) {
    let stiff = (REACH / std::f64::consts::TAU).powi(6);
    let mut grid = Vec::new();
    let mut parts = Vec::new();
    for w in stops.windows(2) {
        let n = ((w[1] - w[0]) / STEP).round().max(1.) as usize;
        parts.push((grid.len(), n, (w[1] - w[0]) / n as f64));
        grid.extend((0..n).map(|k| w[0] + (w[1] - w[0]) * k as f64 / n as f64));
    }
    grid.push(stops[stops.len() - 1]);
    let n = grid.len();
    // band[i][j] is the entry in row i, column i - j.
    let (mut band, mut right) = (vec![[0f64; 4]; n], vec![[0f64; 2]; n]);
    let mut observations = Vec::with_capacity(n + parts.len() - 1);
    let mut stiffness = Vec::with_capacity(n);
    const THIRD: [f64; 4] = [-1., 3., -3., 1.];
    for &(first, count, h) in &parts {
        for k in first..=first + count {
            // Read just inside this part: weights may change at its ends.
            let end = k == first + count;
            let (p, c) = t.read(points, if end { grid[k] - 1e-9 } else { grid[k] + 1e-9 });
            let m = c * h * if end || k == first { 0.5 } else { 1. };
            observations.push((k, p, m));
            band[k][0] += m;
            for d in 0..2 {
                right[k][d] += m * p[d];
            }
        }
        for k in first..(first + count + 1).saturating_sub(3) {
            let e = stiff / h.powi(5) * 0.5f64.powi(6 * i32::from(halvings(grid[k] + 1.5 * h)));
            stiffness.push((k, e));
            for a in 0..4 {
                for b in 0..=a {
                    band[k + a][a - b] += e * THIRD[a] * THIRD[b];
                }
            }
        }
    }
    for &(s, p) in pins {
        let i = grid.partition_point(|&v| v < s - 1e-6);
        if i < n && (grid[i] - s).abs() < 1e-6 {
            let m = 1e6 * band[i][0].max(1.);
            band[i][0] += m;
            for d in 0..2 {
                right[i][d] += m * p[d];
            }
        }
    }
    for i in 0..n {
        for j in (0..=3.min(i)).rev() {
            let c = i - j;
            let mut v = band[i][j];
            for m in j + 1..=3.min(i) {
                v -= band[i][m] * band[c][m - j];
            }
            band[i][j] = if j == 0 { v.max(1e-300).sqrt() } else { v / band[c][0] };
        }
    }
    let mut x = right;
    for i in 0..n {
        x[i] = [0, 1].map(|d| {
            let mut v = x[i][d];
            for j in 1..=3.min(i) {
                v -= band[i][j] * x[i - j][d];
            }
            v / band[i][0]
        });
    }
    for i in (0..n).rev() {
        x[i] = [0, 1].map(|d| {
            let mut v = x[i][d];
            for j in 1..=3.min(n - 1 - i) {
                v -= band[i + j][j] * x[i + j][d];
            }
            v / band[i][0]
        });
    }
    let mut cost = 0.;
    for (k, p, weight) in observations {
        cost += weight * far(p, x[k]).powi(2);
    }
    for (k, e) in stiffness {
        let third = [0, 1].map(|d| (0..4).map(|a| THIRD[a] * x[k + a][d]).sum::<f64>());
        for difference in third {
            cost += e * difference.powi(2);
        }
    }
    let path = Path(
        parts
            .iter()
            .map(|&(first, count, _)| Stretch {
                from: grid[first],
                to: grid[first + count],
                points: x[first..=first + count].to_vec(),
            })
            .collect(),
    );
    (path, cost)
}

/// Where an outline keeps its corners and how tight it bends, both decided once.
struct Shape {
    corners: Vec<bool>,
    halvings: Vec<u8>,
}

/// How a corner can go: with how many halvings of the scale beside it, and at what loss of fit.
/// The least of these goes first.
struct Offer {
    halvings: u8,
    loss: f64,
    knot: usize,
    stamp: u32,
}
impl PartialEq for Offer {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for Offer {}
impl PartialOrd for Offer {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Offer {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        self.halvings
            .cmp(&o.halvings)
            .then(self.loss.total_cmp(&o.loss))
            .then(self.knot.cmp(&o.knot))
            .then(self.stamp.cmp(&o.stamp))
    }
}

impl Shape {
    /// Every knot at which the fitted curves turn starts as a corner, and those that noise
    /// explains go, weakest first. So a corner is judged with its true neighbors in place, and
    /// teeth stay teeth.
    fn new(t: &Track) -> Self {
        let mut shape = Shape { corners: t.turns.clone(), halvings: vec![0; t.length.ceil() as usize + 1] };
        // True tight bends between the corners first, or a corner beside one would take the blame.
        shape.tighten(t);
        let mut stamps = vec![0u32; t.knots.len()];
        let mut offers: BinaryHeap<Reverse<Offer>> =
            (0..t.knots.len()).filter_map(|k| shape.offer(t, k, 0)).map(Reverse).collect();
        while let Some(Reverse(offer)) = offers.pop() {
            let k = offer.knot;
            if !shape.corners[k] || stamps[k] != offer.stamp {
                continue;
            }
            shape.corners[k] = false;
            let place = t.knots[k].0;
            if offer.halvings > 0 {
                shape.raise(t, place, |old| old.max(offer.halvings));
            }
            // What is left of the corners in reach stands on other ground now.
            let reach = (NEAR + WINDOW).min(t.length / 2.);
            let near = t.knots_in(place - reach, place + reach).map(|n| n.1).filter(|&n| shape.corners[n]);
            for n in near {
                stamps[n] += 1;
                offers.extend(shape.offer(t, n, stamps[n]).map(Reverse));
            }
        }
        shape.tighten(t);
        shape
    }

    fn bin(&self, t: &Track, s: f64) -> usize {
        (t.wrap(s) as usize).min(self.halvings.len() - 1)
    }

    /// Change the scale within `WINDOW` of a place.
    fn raise(&mut self, t: &Track, place: f64, change: impl Fn(u8) -> u8) {
        let mut last = usize::MAX;
        for k in -WINDOW as i32..=WINDOW as i32 {
            let s = place + f64::from(k);
            if !t.closed && !(0. ..=t.length).contains(&s) {
                continue;
            }
            let i = self.bin(t, s);
            if i != last {
                self.halvings[i] = change(self.halvings[i]);
                last = i;
            }
        }
    }

    /// Corners between two places, with the places.
    fn stops(&self, t: &Track, from: f64, to: f64, without: Option<usize>) -> Vec<f64> {
        let mut stops = vec![from];
        stops.extend(t.knots_in(from, to).filter(|&(_, k)| self.corners[k] && Some(k) != without).map(|k| k.0));
        stops.push(to);
        stops
    }

    /// The least that a corner can be replaced by, if noise explains the difference.
    fn offer(&self, t: &Track, knot: usize, stamp: u32) -> Option<Offer> {
        if !self.corners[knot] {
            return None;
        }
        let place = t.knots[knot].0;
        let (from, to) = if t.closed {
            let r = NEAR.min(t.length / 2.);
            (place - r, place + r)
        } else {
            ((place - NEAR).max(0.), (place + NEAR).min(t.length))
        };
        // At the scale of a tight detail nearby, a smooth curve could pass for any corner.
        // Let neighboring detail shorten the scale once. Only evidence
        // for a bend at this knot can justify a second halving here.
        let scale = |s: f64| self.halvings[self.bin(t, s)].min(1);
        let (sharp, cornered) = smooth(t, &t.mean, &self.stops(t, from, to, None), &[], &scale);
        let open = self.stops(t, from, to, Some(knot));
        // Noise cannot tell a corner from a small bend, but the sides can. Along a bend they turn
        // too, and beside a kink they turn back. At a drawn corner the turn is all in one place.
        let own = bend(sharp.read(place, false).1, sharp.read(place, true).1);
        let alone = [ARM, WINDOW].iter().all(|r| {
            let around = bend(sharp.read(place - r, true).1, sharp.read(place + r, false).1) / own;
            (1. / ALONE..ALONE).contains(&around)
        });
        std::iter::once(0).chain(scale(place) + 1..=if alone { 0 } else { BEND }).find_map(|halvings| {
            let (path, cost) = smooth(t, &t.mean, &open, &[], &|s| {
                if (s - place).abs() < WINDOW { scale(s).max(halvings) } else { scale(s) }
            });
            let loss = cost - cornered;
            let tight = path.0.iter().any(|part| {
                let (mut s, end) = (part.from.max(place - WINDOW), part.to.min(place + WINDOW) - ARM);
                while s <= end {
                    if bend(path.read(s, true).1, path.read(s + ARM, false).1).abs() > ARM / TIGHT {
                        return true;
                    }
                    s += 1.;
                }
                false
            });
            if tight {
                return None;
            }
            (loss < EVIDENCE).then_some(Offer { halvings, loss, knot, stamp })
        })
    }

    /// Shorten the scale wherever the path misses the pixels by more than noise.
    fn tighten(&mut self, t: &Track) {
        for _ in 0..=TIGHTEST {
            let path = self.path(t, &t.mean, &[]);
            let n = self.halvings.len();
            let miss: Vec<f64> = (0..n)
                .map(|i| {
                    let s = (i as f64 + 0.5).min(t.length);
                    let (p, weight) = t.read(&t.mean, s);
                    weight * far(p, path.read(s, true).0).powi(2)
                })
                .collect();
            let mut found = vec![false; n];
            let half = WINDOW as usize / 2;
            // A closed mark can be shorter than either side of the window.
            let wrap = |at: usize, back: usize| (at + n - back % n) % n;
            for i in 0..n {
                let window: f64 = if t.closed {
                    (0..2 * half).map(|k| miss[wrap(i + k, half)]).sum()
                } else {
                    miss[i.saturating_sub(half)..(i + half).min(n)].iter().sum()
                };
                if window <= MISFIT {
                    continue;
                }
                for k in 0..=4 * half {
                    let at = i + k;
                    if t.closed {
                        found[wrap(at, 2 * half)] = true;
                    } else if at >= 2 * half && at - 2 * half < n {
                        found[at - 2 * half] = true;
                    }
                }
            }
            let mut changed = false;
            for (h, found) in self.halvings.iter_mut().zip(found) {
                if found && *h < TIGHTEST {
                    *h += 1;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    /// The path of the whole outline. A closed one is solved with both ends run on past the seam.
    fn path(&self, t: &Track, points: &[Point], pins: &[(f64, Point)]) -> Path {
        let past = if t.closed { t.length.min(1.5 * NEAR) } else { 0. };
        smooth(t, points, &self.stops(t, -past, t.length + past, None), pins, &|s| self.halvings[self.bin(t, s)]).0
    }

    fn draw(&self, t: &Track, pins: &[(f64, Point)]) -> Path {
        let mut path = self.path(t, &self.points(t), pins);
        straighten(t, &mut path, &self.corners);
        path
    }

    /// The outline's points for the last solve: beside corners the fitted curves, else the mean.
    fn points(&self, t: &Track) -> Vec<Point> {
        let mut points = t.mean.clone();
        for (&(place, _), _) in t.knots.iter().zip(&self.corners).filter(|(_, corner)| **corner) {
            for shift in if t.closed { &[-1., 0., 1.][..] } else { &[0.][..] } {
                let s = place + shift * t.length;
                let first = t.at.partition_point(|&v| v < s - SHARP);
                let end = t.at.partition_point(|&v| v < s + SHARP);
                points[first..end].copy_from_slice(&t.drawn[first..end]);
            }
        }
        points
    }
}

/// A cubic along the path between two places, with the path's directions at both, and how far it
/// leaves the path.
fn cubic_along(path: &Path, from: f64, to: f64, ends: [Point; 2]) -> ([f64; 8], f64) {
    let (u, v) = (path.read(from, true).1, path.read(to, false).1);
    let n = (((to - from) * 2.).ceil() as usize).clamp(6, 48);
    let mut places: Vec<(f64, Point)> = (1..n)
        .map(|k| {
            let t = k as f64 / n as f64;
            (t, path.read(from + (to - from) * t, true).0)
        })
        .collect();
    let (chord, third) = (far(ends[0], ends[1]), (to - from) / 3.);
    let build = |[a, b]: [f64; 2]| {
        [
            ends[0][0],
            ends[0][1],
            ends[0][0] + a * u[0],
            ends[0][1] + a * u[1],
            ends[1][0] - b * v[0],
            ends[1][1] - b * v[1],
            ends[1][0],
            ends[1][1],
        ]
    };
    let mut curve = build([third; 2]);
    let mut off = 0f64;
    for _ in 0..4 {
        let (mut m, mut r) = ([[0f64; 2]; 2], [0f64; 2]);
        for &(t, p) in &places {
            let b = basis(t);
            let a = [[b[1] * u[0], b[1] * u[1]], [-b[2] * v[0], -b[2] * v[1]]];
            for i in 0..2 {
                for j in 0..2 {
                    m[i][j] += a[i][0] * a[j][0] + a[i][1] * a[j][1];
                }
                for k in 0..2 {
                    r[i] += a[i][k] * (p[k] - (b[0] + b[1]) * ends[0][k] - (b[2] + b[3]) * ends[1][k]);
                }
            }
        }
        // On a straight run the lengths of the handles are open. Prefer a third.
        let hold = 1e-3 * (m[0][0] + m[1][1]);
        for i in 0..2 {
            m[i][i] += hold;
            r[i] += hold * third;
        }
        let det = m[0][0] * m[1][1] - m[0][1] * m[1][0];
        if det <= 0. {
            break;
        }
        let arms = [(r[0] * m[1][1] - r[1] * m[0][1]) / det, (r[1] * m[0][0] - r[0] * m[1][0]) / det];
        curve = build(arms.map(|a| a.clamp(third * 0.02, (2. * third).max(chord / 3.))));
        off = 0.;
        for (t, p) in &mut places {
            // Move each place to the foot of its point, so that only the distance off the curve counts.
            let (q, w) = (sample(&curve, *t), 1. - *t);
            let d = [0, 1].map(|k| {
                3. * (w * w * (curve[2 + k] - curve[k])
                    + 2. * w * *t * (curve[4 + k] - curve[2 + k])
                    + *t * *t * (curve[6 + k] - curve[4 + k]))
            });
            let l = d[0] * d[0] + d[1] * d[1];
            if l > 0. {
                *t = (*t - ((q[0] - p[0]) * d[0] + (q[1] - p[1]) * d[1]) / l).clamp(0., 1.);
            }
            off = off.max(far(sample(&curve, *t), *p));
        }
    }
    (curve, off)
}

/// Boundary samples at which each curve can be split, with their fractional contour indices.
///
/// `publish_splits` takes a sample only if it belongs to this very curve and lies inside it in
/// every region that shows it. A curve without such a sample stays one cubic.
fn splittable(g: &FittedGeometry) -> Vec<Vec<(f64, usize)>> {
    let mut found: Vec<Option<Vec<(f64, usize)>>> = vec![None; g.cubic_storage_slots];
    let mut sides = vec![[0usize; 2]; g.cubic_storage_slots];
    for r in &g.regions {
        for e in r.edges.iter().filter(|e| e[1] != 0) {
            let (slot, back, n, first) = (e[0] as usize, e[1] == 2, r.contour.len(), e[5] as usize);
            sides[slot][usize::from(back)] += 1;
            let length = (e[6] as usize + n - first) % n;
            let own = (1..length)
                .map(|k| (if back { length - k } else { k } as f64 / length as f64, r.contour[(first + k) % n]))
                .filter(|&(_, k)| g.nodes[k].kind == 2 && g.nodes[k].cubic == slot as i32);
            found[slot] = Some(match found[slot].take() {
                None => own.collect(),
                Some(seen) => {
                    let own: HashSet<usize> = own.map(|k| k.1).collect();
                    seen.into_iter().filter(|k| own.contains(&k.1)).collect()
                }
            });
        }
    }
    found
        .into_iter()
        .zip(sides)
        .map(|(s, n)| if matches!(n, [1, 0 | 1]) { s.unwrap_or_default() } else { vec![] })
        .collect()
}

/// Both halves of a cubic, cut nearest to a point.
fn halves(c: &[f64; 8], near: Point) -> [[f64; 8]; 2] {
    let t = (1..64)
        .map(|k| f64::from(k) / 64.)
        .min_by(|&a, &b| far(sample(c, a), near).total_cmp(&far(sample(c, b), near)))
        .unwrap_or(0.5);
    split_at([0, 1, 2, 3].map(|i| [c[2 * i], c[2 * i + 1]]), t).map(flatten)
}

/// A part of a path that one cubic draws.
#[derive(Clone, Copy)]
struct Span {
    chain: usize,
    slot: usize,
    back: bool,
    from: f64,
    to: f64,
    ends: [Point; 2],
}

struct Outline<'a> {
    chain: &'a Chain,
    track: Track,
    path: Path,
    /// Only open outlines need another solve when their ends move.
    shape: Option<Shape>,
}

/// Draw each outline as one smooth path through all its contacts.
///
/// `samples` is the geometry before its curves were fitted to the pixels: it holds each boundary
/// sample where the pixels put it. Curves that get another knot get it there too, so both keep
/// the same structure. Held nodes on the frame or in fine print stay put.
pub(super) fn follow(
    g: &mut FittedGeometry,
    samples: &mut FittedGeometry,
    pieces: &[Piece],
    held: &(dyn Fn(usize) -> bool + Sync),
    flat: bool,
    cancel: &AtomicBool,
) -> Option<()> {
    let runs = runs(samples);
    let chains = chains(g, pieces, flat);
    let mut place: Vec<Point> = g.nodes.iter().map(|n| [n.x, n.y]).collect();
    let pins = |t: &Track, place: &[Point], attached: &dyn Fn(usize) -> bool| {
        t.knots
            .iter()
            .enumerate()
            .filter(|&(k, &(_, n))| held(n) || (k == 0 || k + 1 == t.knots.len()) && attached(n))
            .map(|(_, &(s, n))| (s, place[n]))
            .collect::<Vec<_>>()
    };
    // Flat fills already have a coverage fit. Only a whole, free outline
    // that supports a single oval has stronger evidence for another fit.
    let initial = super::in_order(chains.len(), |c| {
        let chain = &chains[c];
        if cancel.load(Ordering::Relaxed) || flat && !chain.closed {
            return None;
        }
        let track = Track::new(g, samples, &runs, pieces, chain);
        if track.length <= 0. {
            return None;
        }
        let fixed = pins(&track, &place, &|_| false);
        if fixed.is_empty()
            && let Some(path) = oval(&track, flat)
        {
            return Some(Outline { chain, track, path, shape: None });
        }
        if flat {
            return None;
        }
        let shape = Shape::new(&track);
        let path = shape.draw(&track, &fixed);
        Some(Outline { chain, track, path, shape: (!chain.closed).then_some(shape) })
    });
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let mut outlines: Vec<_> = initial.into_iter().flatten().collect();
    if outlines.is_empty() {
        return Some(());
    }
    // A knot belongs to the outline that goes through it. Other outlines end there.
    let mut owner = vec![None; g.nodes.len()];
    for (c, outline) in outlines.iter().enumerate() {
        let t = &outline.track;
        let last = t.knots.len() - 1;
        for (k, &(s, n)) in t.knots.iter().enumerate() {
            if t.closed || k != 0 && k != last {
                owner[n] = Some((c, s));
            }
        }
    }
    // Outlines that end on others move with them, and others may end on those in turn.
    for round in 0..3 {
        if round > 0 {
            for outline in &mut outlines {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                if let Some(shape) = &outline.shape {
                    let t = &outline.track;
                    outline.path = shape.draw(t, &pins(t, &place, &|n| owner[n].is_some()));
                }
            }
        }
        for (n, o) in owner.iter().enumerate() {
            if let Some((c, s)) = *o
                && !held(n)
            {
                place[n] = outlines[c].path.read(s, true).0;
            }
        }
    }
    // Ends on which no outline goes through meet halfway.
    let mut open = std::collections::BTreeMap::<usize, Vec<Point>>::new();
    for outline in outlines.iter().filter(|o| !o.track.closed) {
        let (t, path) = (&outline.track, &outline.path);
        for ((s, n), after) in [(t.knots[0], true), (t.knots[t.knots.len() - 1], false)] {
            if owner[n].is_none() && !held(n) {
                open.entry(n).or_default().push(path.read(s, after).0);
            }
        }
    }
    for (n, v) in open {
        place[n] = [0, 1].map(|k| v.iter().map(|p| p[k]).sum::<f64>() / v.len() as f64);
    }

    // Curves that are on no outline keep their shape, and their ends follow the knots.
    let mut outlined = vec![false; pieces.len()];
    for &(i, _) in outlines.iter().flat_map(|o| &o.chain.parts) {
        outlined[i] = true;
    }
    for (piece, _) in pieces.iter().zip(outlined).filter(|(_, o)| !o) {
        let Some(c) = piece.curve else { continue };
        let p = &mut g.cubics[c].points;
        for (end, at, handle) in [(0, 0, 2), (1, 6, 4)] {
            let target = place[piece.ends[end]];
            for (k, value) in target.into_iter().enumerate() {
                p[handle + k] += value - p[at + k];
            }
            p[at..at + 2].copy_from_slice(&target);
        }
    }
    for (n, p) in g.nodes.iter_mut().zip(&place) {
        [n.x, n.y] = *p;
    }

    let mut spans = Vec::new();
    for (c, outline) in outlines.iter().enumerate() {
        let (chain, t) = (outline.chain, &outline.track);
        for (k, &(i, back)) in chain.parts.iter().enumerate() {
            let Some(curve) = pieces[i].curve else { continue };
            let (from, to) = (t.knots[k], t.knots.get(k + 1).copied().unwrap_or((t.length, t.knots[0].1)));
            spans.push(Span {
                chain: c,
                slot: g.cubics[curve].index,
                back,
                from: from.0,
                to: to.0,
                ends: [place[from.1], place[to.1]],
            });
        }
    }
    // Where one cubic cannot follow the path, a boundary sample becomes another smooth knot.
    for _ in 0..5 {
        let slots = cubic_slots(g);
        let inside = splittable(samples);
        let (mut drawn, mut before, mut more) = (vec![], vec![], vec![]);
        for span in &spans {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let path = &outlines[span.chain].path;
            let (whole, off) = cubic_along(path, span.from, span.to, span.ends);
            let curve = slots[span.slot]?;
            g.cubics[curve].points = if span.back { reverse_cubic_points(&whole) } else { whole };
            if off <= FOLLOW {
                continue;
            }
            // A handful of places along the curve will do. Trying every sample would square the work.
            let choices = &inside[span.slot];
            let best = (0..choices.len())
                .step_by(choices.len().div_ceil(12).max(1))
                .filter_map(|k| {
                    let (share, node) = choices[k];
                    let s = span.from + (span.to - span.from) * if span.back { 1. - share } else { share };
                    if s - span.from < 2. || span.to - s < 2. {
                        return None;
                    }
                    let m = path.read(s, true).0;
                    let ((a, x), (b, y)) = (
                        cubic_along(path, span.from, s, [span.ends[0], m]),
                        cubic_along(path, s, span.to, [m, span.ends[1]]),
                    );
                    Some((x.max(y), s, m, node, [a, b]))
                })
                .min_by(|a, b| a.0.total_cmp(&b.0));
            let Some((left, s, m, node, [a, b])) = best else { continue };
            if left > off * 0.8 {
                continue;
            }
            before.push(SourceSplit { slot: span.slot, node, curves: halves(&samples.cubics[curve].points, m) });
            drawn.push(SourceSplit {
                slot: span.slot,
                node,
                curves: if span.back { [reverse_cubic_points(&b), reverse_cubic_points(&a)] } else { [a, b] },
            });
            let second = g.cubic_storage_slots + drawn.len() - 1;
            let ids = if span.back { [second, span.slot] } else { [span.slot, second] };
            more.push(Span { slot: ids[0], to: s, ends: [span.ends[0], m], ..*span });
            more.push(Span { slot: ids[1], from: s, ends: [m, span.ends[1]], ..*span });
        }
        if drawn.is_empty() {
            break;
        }
        publish_splits(samples, &before)?;
        publish_splits(g, &drawn)?;
        spans = more;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contour_fitting::{Cubic, FitRegion};
    use crate::fitting::FitNode;

    /// Contrast of a strong JPEG edge: its error is a tenth of a pixel.
    const CLEAR: f64 = 100.;

    /// Even noise of variance `1 / CLEAR` per pixel of length, the same in every run.
    struct Noise(u64);
    impl Noise {
        fn next(&mut self) -> f64 {
            let mut sum = 0.;
            for _ in 0..12 {
                self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                sum += (self.0 >> 33) as f64 / (1u64 << 31) as f64;
            }
            (sum - 6.) / CLEAR.sqrt()
        }
    }

    /// An outline through `points` with a turning knot at each of `knots`, off by noise that is
    /// steady over a pixel of length.
    fn track(points: &[Point], knots: &[f64], closed: bool, seed: u64) -> Track {
        let mut noise = Noise(seed);
        let mut t = Track {
            at: vec![],
            mean: vec![],
            drawn: vec![],
            weight: vec![],
            knots: vec![],
            turns: vec![],
            length: 0.,
            closed,
        };
        let mut off = 0.;
        for (i, p) in points.iter().enumerate() {
            let before = t.length;
            if i > 0 {
                t.length += far(points[i - 1], *p);
            }
            if i == 0 || t.length.floor() > before.floor() {
                off = noise.next();
            }
            t.at.push(t.length);
            // Along the line an error means nothing.
            let (a, b) = (points[i.saturating_sub(1)], points[(i + 1).min(points.len() - 1)]);
            let l = far(a, b);
            t.mean.push([p[0] - off * (b[1] - a[1]) / l, p[1] + off * (b[0] - a[0]) / l]);
            t.weight.push(CLEAR);
        }
        t.drawn = t.mean.clone();
        let last = t.length;
        t.knots = knots.iter().enumerate().map(|(n, &s)| (s, n)).collect();
        if !closed {
            t.knots.insert(0, (0., knots.len()));
            t.knots.push((last, knots.len() + 1));
        }
        t.turns = t.knots.iter().map(|k| closed || k.0 > 0. && k.0 < last).collect();
        t
    }

    /// Points every half pixel along straight sides.
    fn sides(corners: &[Point]) -> (Vec<Point>, Vec<f64>) {
        let (mut points, mut knots, mut length) = (vec![corners[0]], vec![], 0.);
        for w in corners.windows(2) {
            let l = far(w[0], w[1]);
            let n = (l / STEP).round() as usize;
            points.extend((1..=n).map(|k| mix(w[0], w[1], k as f64 / n as f64)));
            length += l;
            knots.push(length);
        }
        knots.pop();
        (points, knots)
    }

    fn corners(t: &Track) -> usize {
        Shape::new(t).corners.iter().filter(|c| **c).count()
    }

    #[test]
    fn an_outline_goes_through_a_seam_of_more_contrast() {
        // Steps of 30 and 66 in line, and a seam of 54 that ends on them.
        assert_eq!(outline_through(&[(54., [0., 1.]), (30., [-1., 0.]), (66., [1., 0.])]), Some([1, 2]));
    }

    #[test]
    fn a_corner_at_a_contact_beats_a_faint_seam_in_line_with_its_side() {
        let arms = [(12.3, [0.82, 0.57]), (6.1, [-0.67, -0.75]), (12.7, [-0.57, 0.82])];
        assert_eq!(outline_through(&arms), Some([0, 2]));
    }

    #[test]
    fn a_short_arm_is_no_proof_of_a_bend() {
        // The second arm is one pixel long, so its direction is mostly the pixel grid's.
        assert_eq!(outline_through(&[(20., [1., 0.]), (20., [0., 0.25]), (8., [-1., 0.])]), Some([0, 1]));
    }

    #[test]
    fn straightening_a_side_keeps_the_next_tangent() {
        // The middle side is slightly tilted. The next one leaves at an
        // angle and then bends away, so it cannot be straightened too.
        let (mut pts, mut knots) = sides(&[[-12., 0.], [0., 0.], [0.6, 32.]]);
        let end = 12. + far([0., 0.], [0.6, 32.]);
        knots.push(end);
        pts.extend((1..=64).map(|i| {
            let a = f64::from(i) / 64.;
            let (u, v) = (32. * a.sin(), 32. * (a.cos() - 1.));
            [0.6 + 0.8 * u + 0.6 * v, 32. + 0.6 * u - 0.8 * v]
        }));
        let t = track(&pts, &knots, false, 1);
        let shape = Shape { corners: t.turns.clone(), halvings: vec![0; t.length.ceil() as usize + 1] };
        let mut path = shape.path(&t, &pts, &[]);
        let before = path.read(end, true).1;
        straighten(&t, &mut path, &shape.corners);
        let (p, after) = path.read(end, true);
        assert!((path.read(12., true).0[0] - p[0]).abs() < 1e-12);
        assert!(bend(before, after).abs() < SMOOTH_KNOT, "{before:?} to {after:?}");
    }

    #[test]
    fn false_corners_on_a_small_arc_go() {
        // A half turn of radius 8 between straight sides, cut at five places.
        let mut points: Vec<Point> = (0..40).map(|k| [f64::from(k) * 0.5, 0.]).collect();
        points.extend((0..=50).map(|k| {
            let a = f64::from(k) / 50. * std::f64::consts::PI;
            [20. + 8. * a.sin(), 8. - 8. * a.cos()]
        }));
        points.extend((1..40).map(|k| [20. - f64::from(k) * 0.5, 16.]));
        for seed in 0..50 {
            assert_eq!(corners(&track(&points, &[15., 24., 30., 38., 47.], false, seed)), 0, "seed {seed}");
        }
    }

    #[test]
    fn small_polygon_corners_can_lie_within_a_pixel_of_a_circle() {
        let vertices: Vec<_> = (0..=10)
            .map(|i| {
                let angle = f64::from(i) * std::f64::consts::TAU / 10.;
                [14. * angle.cos(), 14. * angle.sin()]
            })
            .collect();
        let (points, knots) = sides(&vertices);
        let boundary = track(&points, &knots, true, 1);
        assert!(oval(&boundary, true).is_none());
    }

    #[test]
    fn a_short_flat_side_survives_even_when_it_straddles_the_first_knot() {
        for cut in [0., 0.9] {
            let points: Vec<_> = (0..=1200)
                .map(|i| {
                    let angle = f64::from(i) * std::f64::consts::TAU / 1200.;
                    [(100. * angle.cos()).min(100. - cut), 100. * angle.sin()]
                })
                .collect();
            let boundary = track(&points, &[0.], true, 3);
            assert_eq!(oval(&boundary, true).is_some(), cut == 0., "cut {cut}");
        }
    }

    #[test]
    fn an_attached_loop_or_invisible_edge_still_pins_a_flat_outline() {
        let nodes = [[0., 10.], [10., 0.], [10., 20.]].map(|[x, y]| FitNode { x, y, kind: 1, cubic: -1 }).to_vec();
        let geometry = FittedGeometry { layers: None, cubic_storage_slots: 0, cubics: vec![], nodes, regions: vec![] };
        for (ends, contrast) in [([0, 0], CLEAR), ([0, 2], 0.)] {
            let pieces = [
                Piece { ends: [0, 1], curve: None, contrast: CLEAR },
                Piece { ends: [1, 0], curve: None, contrast: CLEAR },
                Piece { ends, curve: None, contrast },
            ];
            let paths = chains(&geometry, &pieces, true);
            assert_eq!(paths.len(), 1);
            assert!(!paths[0].closed);
            assert_eq!(paths[0].parts.len(), 2);
        }
    }

    #[test]
    fn small_repeated_misses_preserve_many_sided_outlines() {
        for (sides_count, radius) in [(20, 54.), (24, 88.)] {
            let vertices: Vec<_> = (0..=sides_count)
                .map(|i| {
                    let angle = f64::from(i) * std::f64::consts::TAU / f64::from(sides_count);
                    [radius * angle.cos(), radius * angle.sin()]
                })
                .collect();
            let (points, knots) = sides(&vertices);
            let boundary = track(&points, &knots, true, 7);
            assert!(oval(&boundary, false).is_some());
            assert!(oval(&boundary, true).is_none(), "{sides_count} sides at radius {radius}");
        }
    }

    #[test]
    fn drawn_corners_stay() {
        let square = sides(&[[0., 0.], [30., 0.], [30., 30.], [0., 30.], [0., 5.]]);
        let teeth = sides(&[[0., 0.], [7., 7.], [14., 0.], [21., 7.], [28., 0.], [35., 7.], [42., 0.]]);
        for (name, (points, knots)) in [("square", square), ("teeth", teeth)] {
            for seed in 0..50 {
                assert_eq!(corners(&track(&points, &knots, false, seed)), knots.len(), "{name}, seed {seed}");
            }
        }
        // A shallow turn beside a noisy straight side must remain a corner too.
        let (points, knots) = sides(&[[0., 0.], [30., 0.], [60., 14.]]);
        for seed in 0..500 {
            assert_eq!(corners(&track(&points, &knots, false, seed)), 1, "25 degree turn, seed {seed}");
        }
    }

    #[test]
    fn noise_on_a_free_curve_goes_and_its_shape_stays() {
        let truth: Vec<Point> = (0..=1000)
            .map(|k| {
                let a = f64::from(k) / 1000. * std::f64::consts::TAU;
                let r = 40. + 9. * (2. * a).cos() + 4. * (3. * a).sin();
                [r * a.cos(), r * a.sin()]
            })
            .collect();
        let knots: Vec<f64> = (0..12).map(|k| 20. * f64::from(k)).collect();
        let t = track(&truth, &knots, true, 7);
        let shape = Shape::new(&t);
        assert!(shape.corners.iter().all(|c| !c));
        let path = shape.path(&t, &shape.points(&t), &[]);
        let off = |p: Point| {
            truth
                .windows(2)
                .map(|w| {
                    let (d, e) = ([w[1][0] - w[0][0], w[1][1] - w[0][1]], [p[0] - w[0][0], p[1] - w[0][1]]);
                    far(p, mix(w[0], w[1], ((d[0] * e[0] + d[1] * e[1]) / (d[0] * d[0] + d[1] * d[1])).clamp(0., 1.)))
                })
                .fold(f64::MAX, f64::min)
        };
        let rms = |points: &[Point]| (points.iter().map(|p| off(*p).powi(2)).sum::<f64>() / points.len() as f64).sqrt();
        let drawn: Vec<Point> = t.at.iter().map(|s| path.read(*s, true).0).collect();
        assert!(rms(&drawn) < 0.5 * rms(&t.mean), "{} from {}", rms(&drawn), rms(&t.mean));
        assert!(drawn.iter().all(|p| off(*p) < 0.15));
    }

    fn cubic(a: Point, b: Point, bow: Point) -> [f64; 8] {
        let (c, d) = (mix(a, b, 1. / 3.), mix(a, b, 2. / 3.));
        [a[0], a[1], c[0] + bow[0], c[1] + bow[1], d[0] + bow[0], d[1] + bow[1], b[0], b[1]]
    }
    fn region(contour: Vec<usize>, edges: Vec<[i64; 7]>) -> FitRegion {
        FitRegion { bgra: [0; 4], pixel_count: 1, color_index: 0, parent: -1, contour, boundary: vec![], edges }
    }

    #[test]
    fn a_ring_of_one_curve_keeps_its_shape() {
        let node = FitNode { x: 10., y: 10., kind: 1, cubic: -1 };
        let points = [10., 10., 30., 10., 10., 30., 10., 10.];
        let mut g = FittedGeometry {
            layers: None,
            cubic_storage_slots: 1,
            cubics: vec![Cubic { index: 0, points }],
            nodes: vec![node],
            regions: vec![region(vec![0], vec![[0, 1, 1, 0, 0, 0, 0]]), region(vec![0], vec![[0, 2, 0, 0, 0, 0, 0]])],
        };
        let before = g.clone();
        let mut samples = g.clone();
        follow(
            &mut g,
            &mut samples,
            &[Piece { curve: Some(0), ends: [0, 0], contrast: CLEAR }],
            &|_| false,
            false,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(g, before);
    }

    #[test]
    fn two_curves_that_meet_at_a_seam_become_one() {
        // A gentle bow, cut in the middle by a faint seam, where both halves bend on their own.
        let nodes =
            [[0., 0.], [30., 6.], [60., 0.], [30., 40.]].map(|[x, y]| FitNode { x, y, kind: 1, cubic: -1 }).to_vec();
        let at = |n: usize| [nodes[n].x, nodes[n].y];
        let cubics = vec![
            Cubic { index: 0, points: cubic(at(0), at(1), [0., 1.4]) },
            Cubic { index: 1, points: cubic(at(1), at(2), [0., 2.0]) },
        ];
        let mut g = FittedGeometry { layers: None, cubic_storage_slots: 2, cubics, nodes, regions: vec![] };
        let mut samples = g.clone();
        let turn = |g: &FittedGeometry| {
            let (a, b) = (&g.cubics[0].points, &g.cubics[1].points);
            bend([a[6] - a[4], a[7] - a[5]], [b[2] - b[0], b[3] - b[1]]).to_degrees().abs()
        };
        assert!(turn(&g) > 1.);
        let pieces = [
            Piece { curve: Some(0), ends: [0, 1], contrast: CLEAR },
            Piece { curve: Some(1), ends: [1, 2], contrast: CLEAR },
            Piece { curve: None, ends: [1, 3], contrast: 4. },
        ];
        let ends = g.nodes.clone();
        follow(&mut g, &mut samples, &pieces, &|n| n != 1, false, &AtomicBool::new(false)).unwrap();
        assert!(turn(&g) < 1e-6, "{}", turn(&g));
        for n in [0, 2, 3] {
            assert_eq!(g.nodes[n], ends[n], "held");
        }
    }
}
