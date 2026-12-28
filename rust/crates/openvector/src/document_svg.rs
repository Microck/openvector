//! Encode fitted paths in sixteenths of a source pixel, retaining finer coordinates at tight junctions.
use crate::{
    decimal_format::stream_hundredths,
    fitting::FitNode,
    svg::{OPAQUE_ALPHA, additive_cutouts},
    vector_file::TextOutput,
    vector_output::{
        VectorOutputError, VectorOutputInput, VectorWriter, read_vector_output, walk_vector_output,
    },
};
use std::{collections::{HashMap, HashSet}, fmt::Write};

pub(crate) const PEER_GROUP: &str = r#"<g class="ov-c">"#;
const PEER_STYLE: &str = "<style>.ov-c{isolation:isolate}.ov-c path{mix-blend-mode:plus-lighter}</style>";

pub(crate) fn svg_color([r, g, b]: [u8; 3]) -> String {
    if [r, g, b].iter().all(|c| c >> 4 == c & 15) {
        format!("#{0:x}{1:x}{2:x}", r >> 4, g >> 4, b >> 4)
    } else {
        format!("#{r:02x}{g:02x}{b:02x}")
    }
}

// The same encoded opacity must be used for both the material key and the attribute.
fn opacity_millis(alpha: u8) -> u16 {
    let a = u32::from(alpha);
    if alpha >= OPAQUE_ALPHA { 1000 }
    else if alpha <= 10 { ((a * 1000 + 127) / 255) as u16 }
    else { (10 * ((a * 100 + 127) / 255)) as u16 }
}

struct Writer<'a> {
    output: &'a mut dyn TextOutput,
    gradient_ids: HashMap<usize, usize>,
    active_gradient: Option<usize>,
    paint_bounds: HashMap<usize, lyon_geom::Box2D<f64>>,
    percent: i32,
    svg: String,
    cents: HashMap<u64, i64>,
    retained: HashSet<[u64; 8]>,
    position: [i64; 2],
    subpath_start: [i64; 2],
    closing_line_bytes: usize,
    last: u8,
    best: String,
    candidate: String,
    grouped: bool,
    level: Option<LevelPaths>,
    active_path: Option<usize>,
    backing_group: bool,
    cutouts: bool,
    canvas_size: [i64; 2],
    shared_paths: HashSet<usize>,
    canvas_backing: bool,
    stroke: bool,
}

#[derive(Default)]
struct LevelPaths {
    materials: HashMap<(Option<usize>, [u8; 3], u16), usize>,
    paths: Vec<LevelPath>,
}

const MIN_SPLIT_SAVING: u64 = 256 * 256;
// Multiplying a grid point by 100 must stay within the 52-bit delta range.
pub(crate) const GRID_LIMIT: u64 = 1 << 45;
const PIXEL_CENTS: i64 = crate::curve_coverage::PATH_UNITS as i64 * 100;

#[derive(Clone, Copy)]
struct PaintBounds {
    min: [i64; 2],
    max: [i64; 2],
}

impl PaintBounds {
    const EMPTY: Self = Self { min: [i64::MAX; 2], max: [i64::MIN; 2] };

    fn include(&mut self, other: Self) {
        for axis in 0..2 {
            self.min[axis] = self.min[axis].min(other.min[axis]);
            self.max[axis] = self.max[axis].max(other.max[axis]);
        }
    }

    fn padded_min(self, axis: usize) -> i64 {
        self.min[axis].div_euclid(PIXEL_CENTS) - 1
    }

    fn padded_max(self, axis: usize) -> i64 {
        (self.max[axis] + PIXEL_CENTS - 1).div_euclid(PIXEL_CENTS) + 1
    }

    fn area(self, canvas_size: [i64; 2]) -> u64 {
        let span = |axis: usize| {
            let start = self.padded_min(axis).clamp(0, canvas_size[axis]);
            let end = self.padded_max(axis).clamp(0, canvas_size[axis]);
            (end - start).max(0) as u64
        };
        span(0) * span(1)
    }
}

struct SolidRegion {
    offset: usize,
    bounds: PaintBounds,
}

#[derive(Default)]
struct LevelPath {
    text: String,
    solid_regions: Vec<SolidRegion>,
}

impl LevelPath {
    fn separator(&self, regions: &[usize], canvas_size: [i64; 2]) -> Option<(Vec<usize>, usize)> {
        if regions.len() < 2 { return None; }
        let mut whole = PaintBounds::EMPTY;
        for &id in regions { whole.include(self.solid_regions[id].bounds); }
        let area = whole.area(canvas_size);
        if area < MIN_SPLIT_SAVING { return None; }

        let mut best_saving = MIN_SPLIT_SAVING - 1;
        let mut best = None;
        for axis in 0..2 {
            let mut ordered = regions.to_vec();
            ordered.sort_by_key(|&id| self.solid_regions[id].bounds.min[axis]);
            let mut suffix = vec![PaintBounds::EMPTY; ordered.len()];
            let mut right = PaintBounds::EMPTY;
            for index in (1..ordered.len()).rev() {
                right.include(self.solid_regions[ordered[index]].bounds);
                suffix[index] = right;
            }
            let mut left = PaintBounds::EMPTY;
            let mut split = None;
            for index in 1..ordered.len() {
                left.include(self.solid_regions[ordered[index - 1]].bounds);
                let right = suffix[index];
                if left.padded_max(axis) >= right.padded_min(axis) { continue; }
                let saving = area.saturating_sub(left.area(canvas_size) + right.area(canvas_size));
                if saving > best_saving {
                    best_saving = saving;
                    split = Some(index);
                }
            }
            if let Some(index) = split { best = Some((ordered, index)); }
        }
        best
    }

    fn write(
        &self,
        output: &mut dyn TextOutput,
        canvas_size: [i64; 2],
    ) -> Result<(), VectorOutputError> {
        let first_split = (self.solid_regions.len() > 1).then(|| {
            let regions = (0..self.solid_regions.len()).collect::<Vec<_>>();
            self.separator(&regions, canvas_size)
        }).flatten();
        let Some((mut ordered, index)) = first_split else {
            output.write(&self.text, false)?;
            return output.write("\"/>", false);
        };
        let mut pending = vec![ordered.split_off(index), ordered];
        let header = &self.text[..self.solid_regions[0].offset];
        while let Some(mut regions) = pending.pop() {
            if let Some((mut ordered, index)) = self.separator(&regions, canvas_size) {
                pending.push(ordered.split_off(index));
                pending.push(ordered);
                continue;
            }
            regions.sort_unstable();
            output.write(header, false)?;
            for id in regions {
                let start = self.solid_regions[id].offset;
                let end = self.solid_regions.get(id + 1).map_or(self.text.len(), |part| part.offset);
                output.write(&self.text[start..end], false)?;
            }
            output.write("\"/>", false)?;
        }
        Ok(())
    }
}

impl Writer<'_> {
    fn rings(&mut self, rings: &[crate::paint_layers::Ring]) {
        self.position = [0, 0];
        self.last = 0;
        for ring in rings {
            let [_, _, _, _, x, y] = *ring.last().unwrap();
            self.command(b'M', &[100 * x, 100 * y]);
            for segment in ring {
                self.command(b'C', &segment.map(|v| 100 * v));
            }
            self.svg.push('Z');
            self.last = b'Z';
        }
    }

    fn shade_gradient(&mut self, i: usize, g: &crate::paint_layers::Gradient) {
        use crate::{curve_coverage::PATH_UNITS, paint_layers::Axis, region_gradient::svg_number};
        let n = |q: f64| svg_number(q * PATH_UNITS, 7);
        let (tag, space) = match g.axis {
            Axis::Radial(q) => {
                ("radialGradient", format!(r#"cx="0" cy="0" r="1" gradientTransform="matrix({})""#, q.map(n).join(" ")))
            }
            Axis::Linear([[x, y], [u, v]]) => {
                ("linearGradient", format!(r#"x1="{}" y1="{}" x2="{}" y2="{}""#, n(x), n(y), n(u), n(v)))
            }
        };
        write!(self.svg, r#"<{tag} id="l{i}" gradientUnits="userSpaceOnUse" {space}>"#).unwrap();
        for &(t, [b, g, r, a]) in &g.stops {
            write!(self.svg, r#"<stop offset="{}" stop-color="{}""#, svg_number(t, 7), svg_color([r, g, b])).unwrap();
            if a != 255 {
                write!(self.svg, r#" stop-opacity="{}""#, svg_number(f64::from(a) / 255., 7)).unwrap();
            }
            self.svg.push_str("/>");
        }
        write!(self.svg, "</{tag}>").unwrap();
    }

    fn shades(&mut self, shades: &[crate::paint_layers::Shade], seq: &mut usize) -> Result<(), VectorOutputError> {
        use crate::{paint_layers::ShadePaint, region_gradient::svg_number};
        for run in shades.chunk_by(|a, b| {
            matches!((&a.paint, &b.paint), (ShadePaint::Solid(p), ShadePaint::Solid(q))
                if p[3] < 255 && q[3] < 255 && p[..3] == q[..3])
        }) {
            let s = &run[0];
            let i = *seq;
            *seq += 1;
            self.checkpoint()?;
            let fill = match &s.paint {
                ShadePaint::Mask(inside) => {
                    write!(self.svg, r#"<mask id="m{i}" mask-type="alpha"><path fill-rule="evenodd" fill="white" d=""#)
                        .unwrap();
                    self.rings(&s.rings);
                    write!(self.svg, r#""/></mask><g mask="url(#m{i})">"#).unwrap();
                    self.shades(inside, seq)?;
                    self.svg.push_str("</g>");
                    continue;
                }
                ShadePaint::Solid([b, g, r, _]) if run.len() > 1 => {
                    // For a common pigment only the transmittances multiply.
                    // Composite coverage in the mask so the browser rounds
                    // the color once, even through many faint bands.
                    let [w, h] = self.canvas_size.map(|v| v * crate::curve_coverage::PATH_UNITS as i64);
                    write!(self.svg, r#"<mask id="m{i}" mask-type="alpha" maskUnits="userSpaceOnUse" x="0" y="0" width="{w}" height="{h}">"#).unwrap();
                    for layer in run {
                        self.checkpoint()?;
                        let ShadePaint::Solid([_, _, _, a]) = layer.paint else { unreachable!() };
                        let opacity = svg_number(f64::from(a) / 255., 7);
                        write!(self.svg, r#"<path fill-rule="evenodd" fill="white" opacity="{opacity}" d=""#).unwrap();
                        self.rings(&layer.rings);
                        self.svg.push_str("\"/>");
                    }
                    let color = svg_color([*r, *g, *b]);
                    write!(self.svg, r#"</mask><path mask="url(#m{i})" fill="{color}" d="M0 0H{w}V{h}H0Z"/>"#).unwrap();
                    continue;
                }
                ShadePaint::Solid([b, g, r, a]) => {
                    let mut paint = format!(r#"fill="{}""#, svg_color([*r, *g, *b]));
                    if *a != 255 {
                        write!(paint, r#" opacity="{}""#, svg_number(f64::from(*a) / 255., 7)).unwrap();
                    }
                    paint
                }
                ShadePaint::Gradient(g) | ShadePaint::Overprint(g) => {
                    self.shade_gradient(i, g);
                    format!(r#"fill="url(#l{i})""#)
                }
            };
            if matches!(s.paint, ShadePaint::Overprint(_)) {
                // Equal exposure per deposit. Reducing the accumulated group
                // by k/(k+1) before each new path keeps the inside opaque.
                write!(self.svg, "<g {fill}>").unwrap();
                for k in (1..s.rings.len()).rev() {
                    write!(self.svg, r#"<g opacity="{}">"#, svg_number(k as f64 / (k + 1) as f64, 7)).unwrap();
                }
                for (j, ring) in s.rings.iter().enumerate() {
                    if j != 0 {
                        self.svg.push_str("</g>");
                    }
                    if let Some(k) = s.rings[..j].iter().position(|v| v == ring) {
                        write!(self.svg, r##"<use xlink:href="#s{i}-{k}"/>"##).unwrap();
                    } else {
                        write!(self.svg, r#"<path id="s{i}-{j}" d=""#).unwrap();
                        self.rings(std::slice::from_ref(ring));
                        self.svg.push_str("\"/>");
                    }
                }
                self.svg.push_str("</g>");
            } else {
                write!(self.svg, r#"<path fill-rule="evenodd" {fill} d=""#).unwrap();
                self.rings(&s.rings);
                self.svg.push_str("\"/>");
            }
        }
        Ok(())
    }

    fn include_bounds(&mut self, id: usize, bounds: lyon_geom::Box2D<f64>) {
        self.paint_bounds.entry(id).and_modify(|b| *b = crate::curve_topology::hull(*b, bounds)).or_insert(bounds);
    }
    fn finish_level(&mut self) -> Result<(), VectorOutputError> {
        if let Some(level) = &mut self.level {
            level.materials.clear();
            for path in level.paths.drain(..) {
                path.write(self.output, self.canvas_size)?;
            }
        }
        Ok(())
    }

    fn drain(&mut self) -> Result<(), VectorOutputError> {
        if !self.svg.is_empty() {
            self.output.write(&self.svg, false)?;
            self.svg.clear();
        }
        Ok(())
    }
    fn checkpoint(&mut self) -> Result<(), VectorOutputError> {
        if self.svg.len() >= 8192 {
            self.output.progress(self.percent)?;
            self.drain()?;
        }
        Ok(())
    }
    fn coordinate(cache: &mut HashMap<u64, i64>, value: f64) -> Result<i64, VectorOutputError> {
        if let Some(&n) = cache.get(&value.to_bits()) {
            return Ok(n);
        }
        let scaled = value * crate::curve_coverage::PATH_UNITS;
        let cents = if scaled.fract() == 0. && scaled.abs() < GRID_LIMIT as f64 {
            (scaled as i64) * 100
        } else {
            stream_hundredths(value).and_then(|n| n.checked_mul(crate::curve_coverage::PATH_UNITS as i64))
                .ok_or_else(|| VectorOutputError("Coordinate exceeds integer SVG range".into()))?
        };
        if cents.unsigned_abs() > (1_u64 << 52) {
            return Err(VectorOutputError(
                "Coordinate exceeds exact SVG delta range".into(),
            ));
        }
        cache.insert(value.to_bits(), cents);
        Ok(cents)
    }

    fn command(&mut self, cmd: u8, numbers: &[i64]) {
        if cmd == b'M' && self.closing_line_bytes > 0 {
            let path = &mut self.level.as_mut().unwrap().paths[self.active_path.unwrap()].text;
            path.truncate(path.len() - self.closing_line_bytes);
            path.push('Z');
            self.last = b'Z';
        }
        self.closing_line_bytes = 0;
        self.best.clear();
        let mut chosen = cmd;
        let mut consider = |op: u8, vals: &[i64]| {
            let implicit = (op == self.last && !op.eq_ignore_ascii_case(&b'M'))
                || matches!((self.last, op), (b'M', b'L') | (b'm', b'l'));
            let word = &mut self.candidate;
            word.clear();
            if !implicit {
                word.push(op as char);
            }
            for (i, n) in vals.iter().enumerate() {
                if (i != 0 || implicit) && *n >= 0 {
                    word.push(' ');
                }
                if n % 100 == 0 {
                    write!(word, "{}", n / 100).unwrap();
                } else {
                    let magnitude = n.unsigned_abs();
                    if *n < 0 { word.push('-'); }
                    if magnitude >= 100 { write!(word, "{}", magnitude / 100).unwrap(); }
                    if magnitude % 10 == 0 {
                        write!(word, ".{}", magnitude % 100 / 10).unwrap();
                    } else {
                        write!(word, ".{:02}", magnitude % 100).unwrap();
                    }
                }
            }
            if self.best.is_empty() || word.len() < self.best.len() {
                std::mem::swap(&mut self.best, word);
                chosen = op;
            }
        };
        consider(cmd, numbers);
        let mut delta = [0; 6];
        for (i, &v) in numbers.iter().enumerate() {
            delta[i] = v - self.position[i % 2];
        }
        consider(cmd.to_ascii_lowercase(), &delta[..numbers.len()]);
        if cmd == b'L' {
            for (i, axis) in [(0, b'H'), (1, b'V')] {
                if delta[1 - i] == 0 {
                    consider(axis, &numbers[i..=i]);
                    consider(axis.to_ascii_lowercase(), &delta[i..=i]);
                }
            }
        }
        if let Some(index) = self.active_path {
            let path = &mut self.level.as_mut().unwrap().paths[index];
            path.text.push_str(&self.best);
            if let Some(region) = path.solid_regions.last_mut() {
                for point in numbers.chunks_exact(2) {
                    let point = [point[0], point[1]];
                    region.bounds.include(PaintBounds { min: point, max: point });
                }
            }
            if cmd == b'M' {
                self.subpath_start = [numbers[0], numbers[1]];
            } else if cmd == b'L' && numbers == self.subpath_start {
                self.closing_line_bytes = self.best.len();
            }
        } else {
            self.svg.push_str(&self.best);
        }
        self.last = chosen;
        self.position.copy_from_slice(&numbers[numbers.len() - 2..]);
    }
    fn path(&mut self, color: &[u8; 4], inherit_fill: bool, gradient: Option<usize>, shared: Option<usize>) {
        self.position = [0, 0];
        self.last = 0;
        let prefix = if let Some(i) = self.active_path {
            &mut self.level.as_mut().unwrap().paths[i].text
        } else {
            &mut self.svg
        };
        prefix.push_str("<path");
        if let Some(id) = shared {
            write!(prefix, " id=\"s{id}\"").unwrap();
        }
        let [blue, green, red, _] = *color;
        if let Some(id) = gradient {
            write!(prefix, " fill=\"url(#p{id})\"").unwrap();
        } else if !inherit_fill && [red, green, blue] != [0; 3] {
            write!(prefix, " fill=\"{}\"", svg_color([red, green, blue])).unwrap();
        }
        if self.stroke {
            write!(prefix, " stroke=\"#{red:02x}{green:02x}{blue:02x}\" stroke-width=\"1.5\"").unwrap();
        }
        let opacity = opacity_millis(color[3]);
        if opacity == 0 {
            prefix.push_str(r#" opacity="0""#);
        } else if opacity < 1000 {
            let fraction = format!("{opacity:03}");
            write!(prefix, r#" opacity=".{}""#, fraction.trim_end_matches('0')).unwrap();
        }
        prefix.push_str(" d=\"");
    }
    fn open_backing_group(&mut self) {
        if !self.backing_group {
            self.svg.push_str("<g class=\"openvector-backing\" xmlns:xlink=\"http://www.w3.org/1999/xlink\">");
            self.backing_group = true;
        }
    }
    fn point(&mut self, x: f64, y: f64) -> Result<[i64; 2], VectorOutputError> {
        Ok([Self::coordinate(&mut self.cents, x)?, Self::coordinate(&mut self.cents, y)?])
    }
}
impl VectorWriter for Writer<'_> {
    type Error = VectorOutputError;
    fn progress(&mut self, percent: i32) -> Result<(), Self::Error> {
        self.drain()?;
        self.percent = percent;
        self.output.progress(percent)
    }
    fn accept_color(&mut self, color: &[u8; 4]) -> bool {
        color[3] != 0
    }
    fn cutout_backing_alpha(&self) -> Option<u8> {
        (!self.stroke && !self.canvas_backing).then_some(255)
    }
    fn reuse_backing(&mut self, region: usize, color: &[u8; 4]) -> Result<bool, Self::Error> {
        // A grouped solid path inherits its fill at each use. A gradient has
        // its own paint, so its visible path cannot supply the backing color.
        if !self.grouped || self.gradient_ids.contains_key(&region) {
            return Ok(false);
        }
        self.open_backing_group();
        self.shared_paths.insert(region);
        let [b, g, r, _] = *color;
        write!(self.svg, r##"<use xlink:href="#s{region}" fill="#{r:02x}{g:02x}{b:02x}"/>"##).unwrap();
        Ok(true)
    }
    fn begin_cutout_backing(&mut self, color: &[u8; 4]) -> Result<(), Self::Error> {
        self.open_backing_group();
        self.path(color, false, None, None);
        Ok(())
    }
    fn begin_paints(&mut self) -> Result<(), Self::Error> {
        if self.backing_group { self.svg.push_str("</g>"); }
        if self.cutouts { self.svg.push_str(PEER_GROUP); }
        Ok(())
    }
    fn next_paint_level(&mut self) -> Result<(), Self::Error> {
        self.drain()?;
        self.finish_level()?;
        if self.cutouts {
            self.svg.push_str("</g>");
            self.svg.push_str(PEER_GROUP);
        }
        Ok(())
    }
    fn begin_group(&mut self, c: &[u8; 4]) -> Result<(), Self::Error> {
        write!(
            self.svg,
            "<g id=\"#{:02x}{:02x}{:02x}{:02x}\" fill=\"#{:02x}{:02x}{:02x}\">",
            c[2], c[1], c[0], c[3], c[2], c[1], c[0]
        )
        .unwrap();
        Ok(())
    }
    fn end_group(&mut self, _: &[u8; 4]) -> Result<(), Self::Error> {
        self.svg.push_str("</g>");
        Ok(())
    }
    fn begin_shape(&mut self, c: &[u8; 4], _: bool) -> Result<(), Self::Error> {
        self.path(c, self.grouped, None, None);
        Ok(())
    }
    fn begin_region(&mut self, region: usize, c: &[u8; 4], _: bool) -> Result<(), Self::Error> {
        let gradient = self.gradient_ids.get(&region).copied();
        self.active_gradient = gradient;
        let shared = self.shared_paths.contains(&region).then_some(region);
        if let Some(level) = &mut self.level {
            let material = (gradient, if gradient.is_some() { [0; 3] } else { [c[0], c[1], c[2]] }, opacity_millis(c[3]));
            if let Some(&index) = level.materials.get(&material) {
                self.active_path = Some(index);
                // A new subpath starts with an absolute move in the compound path.
                self.position = [0, 0];
                self.last = 0;
                let path = &mut level.paths[index];
                if !path.solid_regions.is_empty() {
                    path.solid_regions.push(SolidRegion { offset: path.text.len(), bounds: PaintBounds::EMPTY });
                }
                return Ok(());
            }
            let index = level.paths.len();
            self.active_path = Some(index);
            level.paths.push(LevelPath::default());
            level.materials.insert(material, index);
        }
        self.path(c, self.grouped, gradient, shared);
        if gradient.is_none()
            && self.canvas_size[0] as u64 * self.canvas_size[1] as u64 >= MIN_SPLIT_SAVING
            && let Some(index) = self.active_path
        {
            let path = &mut self.level.as_mut().unwrap().paths[index];
            path.solid_regions.push(SolidRegion { offset: path.text.len(), bounds: PaintBounds::EMPTY });
        }
        Ok(())
    }
    fn end_shape(&mut self, _: &[u8; 4], _: bool) -> Result<(), Self::Error> {
        self.active_gradient = None;
        if let Some(index) = self.active_path.take() {
            let path = &mut self.level.as_mut().unwrap().paths[index].text;
            path.truncate(path.len() - self.closing_line_bytes);
            self.closing_line_bytes = 0;
            path.push('Z');
        } else {
            self.svg.push_str("Z\"/>");
        }
        Ok(())
    }
    fn line(&mut self, a: &FitNode, b: &FitNode, kind: u8) -> Result<(), Self::Error> {
        if let Some(id) = self.active_gradient {
            let [x,y] = self.point(a.x,a.y)?;
            let [u,v] = self.point(b.x,b.y)?;
            self.include_bounds(id, lyon_geom::Box2D::from_points([
                lyon_geom::point(x as f64 / 100., y as f64 / 100.), lyon_geom::point(u as f64 / 100., v as f64 / 100.)
            ]));
        }
        if kind != 0 {
            let p = self.point(a.x, a.y)?;
            self.command(b'M', &p);
        }
        let p = self.point(b.x, b.y)?;
        self.command(b'L', &p);
        self.checkpoint()
    }
    fn cubic(&mut self, p: &[f64; 8], kind: u8, backwards: bool) -> Result<(), Self::Error> {
        if kind != 0 {
            let start = self.point(p[0], p[1])?;
            self.command(b'M', &start);
        }
        let mut nums = [0; 6];
        for (i, &v) in p[2..].iter().enumerate() {
            nums[i] = Self::coordinate(&mut self.cents, v)?;
        }
        let origin = self.position;
        let delta = |i: usize| [nums[i] - origin[0], nums[i+1] - origin[1]];
        let [a,b,end] = [delta(0),delta(2),delta(4)];
        let line = traces_line(a, b, end) && {
            let forward = if backwards { crate::vector_output::reverse_cubic_points(p) } else { *p };
            !self.retained.contains(&forward.map(f64::to_bits))
        };
        if let Some(id) = self.active_gradient {
            let pt = |x:i64,y:i64| lyon_geom::point(x as f64 / 100., y as f64 / 100.);
            let from = pt(origin[0], origin[1]);
            let to = pt(nums[4], nums[5]);
            let bounds = if line {
                lyon_geom::Box2D::from_points([from, to])
            } else {
                lyon_geom::CubicBezierSegment {
                    from, ctrl1: pt(nums[0],nums[1]), ctrl2: pt(nums[2],nums[3]), to,
                }.bounding_box()
            };
            self.include_bounds(id, bounds);
        }
        if line {
            self.command(b'L', &nums[4..]);
        } else if (0..2).all(|k| 3*(a[k]-b[k]) == -end[k] && a[k]%2 == 0) {
            self.command(b'Q', &[origin[0]+3*(a[0]/2),origin[1]+3*(a[1]/2),nums[4],nums[5]]);
        } else {
            self.command(b'C', &nums);
        }
        self.checkpoint()
    }
}

// Use the same rounded coordinates as the path writer. Store only rejected
// moves, keyed in the graph's direction so both faces keep the same curve.
fn retained_curves(
    input: &VectorOutputInput<'_>,
    cache: &mut HashMap<u64, i64>,
    output: &mut dyn TextOutput,
) -> Result<HashSet<[u64; 8]>, VectorOutputError> {
    let g = input.geometry;
    if g.cubics.is_empty() { return Ok(HashSet::new()); }
    // Limit the row index by the graph size even for a sparse, tall viewBox.
    let height = (input.height as usize).min(g.nodes.len().max(1));
    let units = 100. * crate::curve_coverage::PATH_UNITS * (input.height as f64 / height as f64);
    let rejected = crate::curve_topology::rejected_moves(g, height, units, |index, mut c| {
        for p in [&mut c.from, &mut c.ctrl1, &mut c.ctrl2, &mut c.to] {
            p.x = Writer::coordinate(cache, p.x)? as f64;
            p.y = Writer::coordinate(cache, p.y)? as f64;
        }
        let delta = |p: lyon_geom::Point<f64>| {
            [p.x as i64 - c.from.x as i64, p.y as i64 - c.from.y as i64]
        };
        let line = index.is_some() && !c.is_linear(0.)
            && traces_line(delta(c.ctrl1), delta(c.ctrl2), delta(c.to));
        Ok((c, line.then_some(lyon_geom::CubicBezierSegment {
            from: c.from, ctrl1: c.from, ctrl2: c.to, to: c.to,
        })))
    }, || output.progress(0))?;
    Ok(g.cubics.iter().zip(rejected).filter_map(|(curve, reject)|
        reject.then(|| curve.points.map(f64::to_bits))).collect())
}

/// Whether a cubic from the origin with handles `a`, `b` and end point `end`
/// (hundredths of an output unit) can be written as a line. Its handles must
/// lie within one output unit of the chord, with projections ordered along it.
/// Then the curve stays within one unit of the chord: its projection is a
/// Bernstein polynomial with monotone coefficients, and its lateral offset is
/// a convex combination of the handles'. One unit is the output quantization
/// step. The topology check can still veto this chord. Writing it as a
/// line matters beyond bytes: Chromium anti-aliases simple paths
/// analytically, but paths with many near-straight curve points with coarser
/// supersampling, which misplaces flat-art edges by up to ~0.2 px.
fn traces_line(a: [i64; 2], b: [i64; 2], end: [i64; 2]) -> bool {
    const UNIT: i128 = 100;
    let along = |q: [i64; 2]| i128::from(q[0]) * i128::from(end[0]) + i128::from(q[1]) * i128::from(end[1]);
    let across = |q: [i64; 2]| i128::from(q[0]) * i128::from(end[1]) - i128::from(q[1]) * i128::from(end[0]);
    let length = along(end);
    // |across| / |end| <= UNIT, squared to stay in integers. A square too large
    // for i128 is far from any representable bound, so it is not near; a bound
    // too large for i128 exceeds every representable square.
    let near = |q: [i64; 2]| match (across(q).checked_pow(2), length.checked_mul(UNIT * UNIT)) {
        (Some(square), Some(bound)) => square <= bound,
        (Some(_), None) => true,
        (None, _) => false,
    };
    end != [0, 0] && 0 <= along(a) && along(a) <= along(b) && along(b) <= length && near(a) && near(b)
}

// A full-page backing is valid only when every fitted region is opaque and
// the exterior edges tile all four sides without gaps or overlaps.
fn canvas_paint(input: &VectorOutputInput<'_>) -> Option<[u8; 3]> {
    if !input.hidden_regions.is_empty() {
        return None;
    }
    let width = input.width as f64;
    let height = input.height as f64;
    let mut sides: [Vec<(f64, f64)>; 4] = Default::default();
    let mut pixels = 0_u128;
    let mut channels = [0_u128; 3];
    for region in &input.geometry.regions {
        if region.bgra[3] != 255 {
            return None;
        }
        let count = u128::try_from(region.pixel_count).ok()?;
        pixels += count;
        for (sum, value) in channels.iter_mut().zip(region.bgra) {
            *sum += count * u128::from(value);
        }
        for edge in &region.edges {
            if edge[2] != -1 {
                continue;
            }
            if edge[1] != 0 {
                return None;
            }
            let a = &input.geometry.nodes[edge[3] as usize];
            let b = &input.geometry.nodes[edge[4] as usize];
            let (side, from, to) = if a.x == b.x && (a.x == 0.0 || a.x == width) {
                (usize::from(a.x == width), a.y, b.y)
            } else if a.y == b.y && (a.y == 0.0 || a.y == height) {
                (2 + usize::from(a.y == height), a.x, b.x)
            } else {
                return None;
            };
            sides[side].push((from.min(to), from.max(to)));
        }
    }
    if pixels != input.width as u128 * input.height as u128 {
        return None;
    }
    for (mut spans, length) in sides.into_iter().zip([height, height, width, width]) {
        spans.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
        let mut position = 0.0;
        for (start, end) in spans {
            if start != position {
                return None;
            }
            position = end;
        }
        if position != length {
            return None;
        }
    }
    Some(channels.map(|sum| ((sum + pixels / 2) / pixels) as u8))
}

pub fn serialize(
    input: &VectorOutputInput<'_>,
    output: &mut dyn TextOutput,
) -> Result<(), VectorOutputError> {
    serialize_painted(input, None, output)
}

pub(crate) fn serialize_painted(
    input: &VectorOutputInput<'_>,
    paints: Option<&crate::region_gradient::RegionPaints>,
    output: &mut dyn TextOutput,
) -> Result<(), VectorOutputError> {
    let opts = read_vector_output(input, "SVG")?;
    let mut svg = format!(
        "<svg width=\"{}pt\" height=\"{}pt\" viewBox=\"0 0 {} {}\" xmlns=\"http://www.w3.org/2000/svg\">",
        opts.output_width, opts.output_height, opts.width, opts.height
    );
    let surface = crate::paint_layers::surface(input.geometry, &opts);
    let cutouts = surface.is_none() && additive_cutouts(&opts, input.geometry);
    let paints = paints.filter(|p| surface.is_none() && !opts.thin_stroke && !p.is_empty());
    let mut gradient_ids = HashMap::new();
    let mut repeated = HashSet::new();
    if let Some(paints) = paints {
        let mut definitions = HashMap::new();
        for (&region, paint) in paints {
            if crate::vector_output::is_output_region_visible(opts.hidden_size, &opts.hidden_words, region) {
                let key = paint.svg_definition(crate::curve_coverage::PATH_UNITS, None);
                let id = *definitions.entry(key).or_insert(region);
                if id != region {
                    repeated.insert(id);
                }
                gradient_ids.insert(region, id);
            }
        }
    }
    let canvas = cutouts.then(|| canvas_paint(input)).flatten();
    if cutouts {
        svg.push_str(PEER_STYLE);
        if let Some([b, g, r]) = canvas {
            write!(
                svg,
                r##"<rect width="{}" height="{}" fill="#{r:02x}{g:02x}{b:02x}"/>"##,
                opts.width, opts.height
            )
            .unwrap();
        }
    }
    svg.push_str(r#"<g transform="scale(.0625)">"#);
    let mut cents = HashMap::new();
    let retained = if surface.is_some() { Default::default() } else { retained_curves(input, &mut cents, output)? };
    let mut writer = Writer {
        output,
        gradient_ids,
        active_gradient: None,
        paint_bounds: HashMap::new(),
        percent: 0,
        svg,
        cents,
        retained,
        position: [0, 0],
        subpath_start: [0, 0],
        closing_line_bytes: 0,
        last: 0,
        best: String::new(),
        candidate: String::new(),
        grouped: opts.shape_mode == 2,
        level: (cutouts && opts.shape_mode == 0).then(LevelPaths::default),
        active_path: None,
        backing_group: false,
        cutouts,
        canvas_size: [i64::from(opts.width), i64::from(opts.height)],
        shared_paths: Default::default(),
        canvas_backing: canvas.is_some(),
        stroke: opts.thin_stroke,
    };
    if let Some(shades) = surface {
        writer.svg.push_str(r#"<g xmlns:xlink="http://www.w3.org/1999/xlink">"#);
        writer.progress(crate::vector_output::export_progress_percent(0))?;
        writer.shades(&shades.0, &mut 0)?;
        writer.svg.push_str("</g>");
    } else {
        walk_vector_output(input.geometry, &opts, &mut writer)?;
    }
    writer.drain()?;
    writer.finish_level()?;
    if cutouts { writer.svg.push_str("</g>"); }
    writer.svg.push_str("</g>");
    if let Some(paints) = paints.filter(|_| !writer.gradient_ids.is_empty()) {
        writer.svg.push_str("<defs>");
        for (&id, paint) in paints {
            if writer.gradient_ids.get(&id) != Some(&id) { continue; }
            let bounds = writer.paint_bounds.get(&id).copied().filter(|_| !repeated.contains(&id));
            let (tag,body) = paint.svg_definition(crate::curve_coverage::PATH_UNITS, bounds);
            write!(writer.svg, r#"<{tag} id="p{id}"{body}"#).unwrap();
        }
        writer.svg.push_str("</defs>");
    }
    writer.svg.push_str("</svg>");
    writer.drain()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vector_file::collect_text;

    #[test]
    fn solid_partition_keeps_touching_regions_and_holes_in_one_path() {
        let header = r##"<path fill="#123" d=""##;
        let main = "M0 0H1600V1600H0Z M160 160V400H400V160Z";
        let touching = "M1600 0H3200V1600H1600Z";
        let distant = "M11200 11200H12800V12800H11200Z";
        let bounds = |min: [i64; 2], max: [i64; 2]| PaintBounds {
            min: min.map(|v| v * PIXEL_CENTS),
            max: max.map(|v| v * PIXEL_CENTS),
        };
        let path = LevelPath {
            text: format!("{header}{main}{distant}{touching}"),
            solid_regions: vec![
                SolidRegion { offset: header.len(), bounds: bounds([0, 0], [100, 100]) },
                SolidRegion {
                    offset: header.len() + main.len(),
                    bounds: bounds([700, 700], [800, 800]),
                },
                SolidRegion {
                    offset: header.len() + main.len() + distant.len(),
                    bounds: bounds([100, 0], [200, 100]),
                },
            ],
        };
        let output = collect_text(|writer| path.write(writer, [800, 800])).unwrap();
        assert_eq!(output, format!("{header}{main}{touching}\"/>{header}{distant}\"/>"));
    }

    #[test]
    fn straightening_cannot_collapse_a_lens_or_cross_a_neighbor() {
        use crate::contour_fitting::{Cubic, FittedGeometry, FitRegion};
        let node = |x, y| FitNode { x, y, kind: 1, cubic: -1 };
        let face = |contour, edges| FitRegion {
            bgra: [0, 0, 0, 255], pixel_count: 1, color_index: 0, parent: -1,
            contour, edges, boundary: vec![],
        };
        let mut g = FittedGeometry {
            layers: None, cubic_storage_slots: 2,
            nodes: vec![node(1., 1.), node(11., 1.), node(6., 1.)],
            cubics: vec![
                Cubic { index: 0, points: [1., 1., 4., 1.0625, 8., 1.0625, 11., 1.] },
                Cubic { index: 1, points: [11., 1., 8., 0.9375, 4., 0.9375, 1., 1.] },
            ],
            regions: vec![face(vec![0, 1, 2], vec![
                [0, 1, -1, 0, 1, 0, 1], [1, 1, -1, 1, 0, 1, 0],
            ])],
        };
        let export = |g: &FittedGeometry| collect_text(|out|
            serialize(&VectorOutputInput::new(g, 12, 4), out)).unwrap();
        let has_curve = |svg: String| svg.split(" d=\"").skip(1)
            .any(|s| s.split('"').next().unwrap().contains(['C', 'c', 'Q', 'q']));
        assert!(has_curve(export(&g)), "both sides of the lens became the same line");

        g.cubics.truncate(1);
        g.nodes[2] = node(6., 4.);
        g.regions[0].edges = vec![
            [0, 1, -1, 0, 1, 0, 1], [1, 0, -1, 1, 2, 1, 2], [2, 0, -1, 2, 0, 2, 0],
        ];
        assert!(!has_curve(export(&g)), "the chord is safe without the neighbor");
        // A straightened top edge has no control-point overhang. Its
        // object-bounding-box gradient must match an exactly straight edge.
        let gradient = crate::region_gradient::RegionPaint {
            geometry: crate::region_gradient::GradientGeometry::Linear {
                ends: [[1., 1.], [1., 4.]],
            },
            colors: [[0; 3], [255; 3]], middle: None,
        };
        let paints = crate::region_gradient::RegionPaints::from([(0, gradient)]);
        let painted = |g: &FittedGeometry| collect_text(|out|
            serialize_painted(&VectorOutputInput::new(g, 12, 4), Some(&paints), out)).unwrap();
        let mut straight = g.clone();
        straight.cubics[0].points = [1., 1., 4., 1., 8., 1., 11., 1.];
        let reference = painted(&straight);
        assert!(reference.contains("<linearGradient"));
        straight.cubics[0].points = [1., 1., 4., 0.9375, 8., 0.9375, 11., 1.];
        assert_eq!(painted(&straight), reference);

        g.nodes.extend([node(5., 0.), node(7., 0.), node(6., 1.02)]);
        g.regions.push(face(vec![3, 4, 5], vec![
            [0, 0, -1, 3, 4, 0, 1], [1, 0, -1, 4, 5, 1, 2], [2, 0, -1, 5, 3, 2, 0],
        ]));
        assert!(has_curve(export(&g)), "the chord crosses the triangle tip");
    }

    #[test]
    fn near_straight_cubics_become_lines() {
        // A 10-unit chord along x; coordinates are hundredths of a unit.
        let end = [1000, 0];
        assert!(traces_line([333, 0], [667, 0], end));
        assert!(traces_line([300, 100], [700, -100], end), "one unit off the chord");
        assert!(!traces_line([300, 101], [700, 0], end), "just over one unit off");
        assert!(!traces_line([700, 0], [300, 0], end), "handles out of order");
        assert!(!traces_line([300, 0], [1100, 0], end), "handle past the end");
        assert!(!traces_line([0, 0], [0, 0], [0, 0]));
        // A strongly bowed curve at huge coordinates: the cross product's
        // square overflows i128 and must keep the curve, not wrap or panic.
        let end = [1 << 62, 0];
        assert!(!traces_line([1 << 60, 1 << 62], [3 << 60, 1 << 62], end));
    }
}
