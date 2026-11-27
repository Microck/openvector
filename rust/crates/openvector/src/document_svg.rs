//! Document SVG saves store hundredths of a source pixel as integer coordinates.
use crate::{
    decimal_format::{fixed_decimal, stream_hundredths},
    fitting::FitNode,
    svg::{CUTOUT_STYLE, OPAQUE_ALPHA, additive_cutouts},
    vector_file::TextOutput,
    vector_output::{
        VectorOutputError, VectorOutputInput, VectorWriter, read_vector_output, walk_vector_output,
    },
};
use std::{collections::HashMap, fmt::Write};

struct Writer<'a> {
    output: &'a mut dyn TextOutput,
    paints: Option<&'a crate::region_gradient::RegionPaints>,
    percent: i32,
    svg: String,
    cents: HashMap<u64, i64>,
    position: [i64; 2],
    last: u8,
    best: String,
    candidate: String,
    grouped: bool,
    backing_group: bool,
    canvas_backing: bool,
    stroke: bool,
}

impl Writer<'_> {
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
    fn coordinate(&mut self, value: f64) -> Result<i64, VectorOutputError> {
        if let Some(&n) = self.cents.get(&value.to_bits()) {
            return Ok(n);
        }
        let cents = stream_hundredths(value)
            .ok_or_else(|| VectorOutputError("Coordinate exceeds integer SVG range".into()))?;
        if cents.unsigned_abs() > (1_u64 << 52) {
            return Err(VectorOutputError(
                "Coordinate exceeds exact SVG delta range".into(),
            ));
        }
        self.cents.insert(value.to_bits(), cents);
        Ok(cents)
    }

    fn command(&mut self, cmd: u8, numbers: &[i64]) {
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
                write!(word, "{n}").unwrap();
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
        self.svg.push_str(&self.best);
        self.last = chosen;
        self.position.copy_from_slice(&numbers[numbers.len() - 2..]);
    }
    fn path(&mut self, color: &[u8; 4], inherit_fill: bool, gradient: Option<usize>) {
        self.svg.push_str("<path");
        let [blue, green, red, _] = *color;
        if let Some(id) = gradient {
            write!(self.svg, " fill=\"url(#p{id})\"").unwrap();
        } else if !inherit_fill {
            write!(self.svg, " fill=\"#{red:02x}{green:02x}{blue:02x}\"").unwrap();
        }
        if self.stroke {
            write!(self.svg, " stroke=\"#{red:02x}{green:02x}{blue:02x}\" stroke-width=\"9.375\"").unwrap();
        }
        if color[3] < OPAQUE_ALPHA {
            write!(
                self.svg,
                " opacity=\"{}\"",
                fixed_decimal(f64::from(color[3]) / 255., if color[3] <= 10 { 3 } else { 2 })
            )
            .unwrap();
        }
        self.svg.push_str(" d=\"");
        self.position = [0, 0];
        self.last = 0;
    }
    fn finish_backings(&mut self) {
        if self.backing_group {
            self.svg.push_str("</g>");
            self.backing_group = false;
        }
    }
    fn point(&mut self, x: f64, y: f64) -> Result<[i64; 2], VectorOutputError> {
        Ok([self.coordinate(x)?, self.coordinate(y)?])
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
        (!self.stroke && !self.canvas_backing).then_some(OPAQUE_ALPHA)
    }
    fn begin_cutout_backing(&mut self, color: &[u8; 4]) -> Result<(), Self::Error> {
        if !self.backing_group {
            self.svg.push_str("<g class=\"openvector-backing\">");
            self.backing_group = true;
        }
        self.path(color, false, None);
        Ok(())
    }
    fn begin_group(&mut self, c: &[u8; 4]) -> Result<(), Self::Error> {
        self.finish_backings();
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
        self.finish_backings();
        self.path(c, self.grouped, None);
        Ok(())
    }
    fn begin_region(&mut self, region: usize, c: &[u8; 4], _: bool) -> Result<(), Self::Error> {
        self.finish_backings();
        let gradient = self.paints.filter(|p| p.contains_key(&region)).map(|_| region);
        self.path(c, self.grouped, gradient);
        Ok(())
    }
    fn end_shape(&mut self, _: &[u8; 4], _: bool) -> Result<(), Self::Error> {
        self.svg.push_str("Z\"/>");
        Ok(())
    }
    fn line(&mut self, a: &FitNode, b: &FitNode, kind: u8) -> Result<(), Self::Error> {
        if kind != 0 {
            let p = self.point(a.x, a.y)?;
            self.command(b'M', &p);
        }
        let p = self.point(b.x, b.y)?;
        self.command(b'L', &p);
        self.checkpoint()
    }
    fn cubic(&mut self, p: &[f64; 8], kind: u8, _: bool) -> Result<(), Self::Error> {
        if kind != 0 {
            let start = self.point(p[0], p[1])?;
            self.command(b'M', &start);
        }
        let mut nums = [0; 6];
        for (i, &v) in p[2..].iter().enumerate() {
            nums[i] = self.coordinate(v)?;
        }
        self.command(b'C', &nums);
        self.checkpoint()
    }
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
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><svg width=\"{}pt\" height=\"{}pt\" viewBox=\"0 0 {} {}\" version=\"1.1\" xmlns=\"http://www.w3.org/2000/svg\">",
        opts.output_width, opts.output_height, opts.width, opts.height
    );
    let cutouts = additive_cutouts(&opts, input.geometry.regions.len());
    let paints = paints.filter(|p| !opts.thin_stroke && !p.is_empty());
    if let Some(paints) = paints {
        svg.push_str("<defs>");
        for (&region, paint) in paints {
            if crate::vector_output::is_output_region_visible(opts.hidden_size, &opts.hidden_words, region) {
                svg.push_str(&paint.definition(region));
            }
        }
        svg.push_str("</defs>");
    }
    let canvas = cutouts.then(|| canvas_paint(input)).flatten();
    if cutouts {
        svg.push_str(CUTOUT_STYLE);
        if let Some([b, g, r]) = canvas {
            write!(
                svg,
                r##"<rect width="{}" height="{}" fill="#{r:02x}{g:02x}{b:02x}"/>"##,
                opts.width, opts.height
            )
            .unwrap();
        }
        svg.push_str(
            "<g transform=\"scale(.01)\" class=\"openvector-cutouts\" style=\"isolation:isolate\">",
        );
    } else {
        svg.push_str("<g transform=\"scale(.01)\">");
    }
    let mut writer = Writer {
        output,
        paints,
        percent: 0,
        svg,
        cents: HashMap::new(),
        position: [0, 0],
        last: 0,
        best: String::new(),
        candidate: String::new(),
        grouped: opts.shape_mode == 2,
        backing_group: false,
        canvas_backing: canvas.is_some(),
        stroke: opts.thin_stroke,
    };
    walk_vector_output(input.geometry, &opts, &mut writer)?;
    writer.finish_backings();
    writer.svg.push_str("</g></svg>");
    writer.drain()
}
