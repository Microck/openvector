//! PDF 1.4 output with single-byte header, CRLF offsets and alpha resources.
use crate::curve_coverage::PATH_UNITS;
use crate::fitting::FitNode;
use crate::paint_layers::{Axis, Gradient, Ring, Shade, ShadePaint, Surface};
use crate::region_gradient::{svg_number, GradientGeometry, RegionPaint, RegionPaints};
use crate::vector_file::TextOutput;
use crate::vector_output::*;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

const HEADER: &str = "%PDF-1.4\n%\u{c7}\u{ec}\u{8f}\u{a2}\n";

pub fn export_pdf(input: &VectorOutputInput<'_>) -> Result<Vec<u8>, VectorOutputError> {
    export_painted(input, None)
}
pub(crate) fn export_painted(input: &VectorOutputInput<'_>, paints: Option<&RegionPaints>) -> Result<Vec<u8>, VectorOutputError> {
    struct Collector(Vec<u8>);
    impl TextOutput for Collector {
        fn write(&mut self, text: &str, _: bool) -> Result<(), VectorOutputError> {
            for character in text.chars() {
                if character == '\n' { self.0.push(b'\r'); }
                self.0.push(character as u8);
            }
            Ok(())
        }
    }
    let mut output = Collector(Vec::new());
    serialize_painted(input, paints, &mut output)?;
    Ok(output.0)
}
pub fn serialize_pdf(input: &VectorOutputInput<'_>, output: &mut dyn TextOutput) -> Result<(), VectorOutputError> {
    serialize_painted(input, None, output)
}
pub(crate) fn serialize_painted(input: &VectorOutputInput<'_>, paints: Option<&RegionPaints>, output: &mut dyn TextOutput) -> Result<(), VectorOutputError> {
    let options = read_vector_output(input, "PDF")?;
    if let Some(surface) = crate::paint_layers::surface(input.geometry, &options) {
        return serialize_surface(surface, &options, output);
    }
    // A fitted document owns its paint table even when every region has a flat fill.
    // Raw geometry exports retain the recorded native PDF visibility rule.
    let alpha_floor = if paints.is_some() { 0 } else { 10 };
    // Cutouts promise pieces that never overlap, so only a stack may hide its seams.
    // One source pixel hides a seam at any zoom, and the fills cover the stroke again.
    let seam_width = (paints.is_some() && options.shape_mode == 0 && !options.thin_stroke).then(|| {
        let [sx, _, _, sy, _, _] = page_matrix(&options);
        (sx * -sy).sqrt()
    });
    let paints = paints.filter(|p| !options.thin_stroke && !p.is_empty());
    let visible_paints = || paints.into_iter().flatten().filter(|(id,_)|
        is_output_region_visible(options.hidden_size, &options.hidden_words, **id));
    let shaded_groups = visible_paints().map(|(&id,_)| input.geometry.regions[id].bgra).collect();
    let mut writer = PdfWriter { output, formatter: ScaledOutputFormatter::new(&options), position: 0,
        offsets: [0; 9], used_alpha: [false; 256], alpha: 255, outer_alpha: 255, alpha_floor, grouped: false, thin: options.thin_stroke, seam_width, paints, shaded_groups };
    writer.write(HEADER)?;
    writer.object(5)?; writer.write("<</Length 6 0 R>>\nstream\n")?;
    let content_start = writer.position;
    writer.write("0.09375 w\n")?;
    walk_vector_output(input.geometry, &options, &mut writer)?;
    let content_length = writer.position - content_start + 1;
    writer.write("\nendstream\nendobj\n")?;
    writer.object(6)?; writer.write(&format!("{content_length}\nendobj\n"))?;
    writer.object(4)?;
    let mut resources = String::new();
    for (&id, paint) in visible_paints() {
        if resources.is_empty() { resources.push_str("/Pattern <<\n"); }
        resources.push_str(&region_pattern(id, paint, &options));
    }
    if !resources.is_empty() { resources.push_str(">>\n"); }
    writer.write(&format!("<</Type/Page/MediaBox [0 0 {} {}]\n/Parent 3 0 R\n/Resources<</ProcSet[/PDF]\n/ExtGState 8 0 R\n{resources}>>\n/Contents 5 0 R\n>>\nendobj\n", options.width, options.height))?;
    writer.object(3)?; writer.write("<< /Type /Pages /Kids [\n4 0 R\n] /Count 1\n>>\nendobj\n")?;
    writer.object(1)?; writer.write("<</Type /Catalog /Pages 3 0 R\n>>\nendobj\n")?;
    writer.object(7)?; writer.write("<</Type/ExtGState\n/OPM 1>>endobj\n")?;
    writer.object(8)?; writer.write("<</R7\n7 0 R\n")?;
    for alpha in 0..256 { if writer.used_alpha[alpha] {
        let opacity = writer.formatter.component(alpha as u8);
        writer.write(&format!("/Vmt{alpha} <</CA {opacity}/ca {opacity}>>\n"))?;
    } }
    writer.write(">>endobj\n")?;
    writer.object(2)?; writer.write("<</Producer(OpenVector)     \n>>endobj\n")?;
    let xref = writer.position;
    writer.write("xref\n0 9\n0000000000 65535 f\n")?;
    for number in 1..9 { writer.write(&format!("{:010} 00000 n\n", writer.offsets[number]))?; }
    writer.write(&format!("trailer\n<< /Size 10 /Root 1 0 R /Info 2 0 R\n>>\nstartxref\n{xref}\n%%EOF\n"))
}
/// Source pixels, y down, to PDF points, y up.
fn page_matrix(options: &VectorOutputOptions) -> [f64; 6] {
    let sx = f64::from(options.output_width) / f64::from(options.width);
    let sy = f64::from(options.output_height) / f64::from(options.height);
    [sx, 0., 0., -sy, 0., f64::from(options.output_height)]
}
fn numbers(values: &[f64]) -> String { values.iter().map(|&v| svg_number(v, 7)).collect::<Vec<_>>().join(" ") }
fn unit<const N: usize>(color: [u8; N]) -> [f64; N] { color.map(|v| f64::from(v) / 255.) }

/// A shading pattern. Unlike a clipped `sh`, viewers antialias its fills and
/// it can also color a stroke. Pattern space maps to the space of the content
/// stream that names it. Stops rise from 0 to 1 along the axis.
fn pattern<const N: usize>(axis: Axis, matrix: [f64; 6], stops: &[(f64, [f64; N])]) -> String {
    // Start and end the axis at the outer stops. Viewers sample it in few
    // steps, which would be too coarse for a thin ring of a large circle.
    let (first, last) = (stops[0], stops[stops.len() - 1]);
    let [from, to] = if last.0 - first.0 > 1e-6 { [first.0, last.0] } else { [0., 1.] };
    // A zero-length part is a hard edge.
    let ends = [(from, first.1)].into_iter().chain(stops.iter().copied()).chain([(to, last.1)])
        // `numbers` writes seven decimals, and PDF needs rising bounds in the text.
        .map(|(t, color)| (((t - from) / (to - from) * 1e7).round() / 1e7, color)).collect::<Vec<_>>();
    let parts: Vec<_> = ends.windows(2).filter(|p| p[1].0 > p[0].0).collect();
    let part = |p: &[(f64, [f64; N])]| format!("<</FunctionType 2/Domain[0 1]/C0[{}]/C1[{}]/N 1>>", numbers(&p[0].1), numbers(&p[1].1));
    let function = if let [only] = parts[..] { part(only) } else {
        format!("<</FunctionType 3/Domain[0 1]/Functions[{}]/Bounds[{}]/Encode[{}]>>",
            parts.iter().map(|p| part(p)).collect::<String>(),
            numbers(&parts[1..].iter().map(|p| p[0].0).collect::<Vec<_>>()), vec!["0 1"; parts.len()].join(" "))
    };
    let space = if N == 1 { "Gray" } else { "RGB" };
    let (kind, coordinates, matrix) = match axis {
        Axis::Linear([[x, y], [u, v]]) => (2, [from, to].into_iter().flat_map(|t| [x + t * (u - x), y + t * (v - y)]).collect(), matrix),
        Axis::Radial(disk) => (3, vec![0., 0., from, 0., 0., to], multiply(disk, matrix)),
    };
    format!("<</PatternType 2/Matrix[{}]/Shading<</ShadingType {kind}/ColorSpace/Device{space}/Coords[{}]/Function {function}/Extend[true true]>>>>",
        numbers(&matrix), numbers(&coordinates))
}
/// Apply `a`, then `b`.
fn multiply(a: [f64; 6], b: [f64; 6]) -> [f64; 6] {
    let at = |x: f64, y: f64| [x * b[0] + y * b[2], x * b[1] + y * b[3]];
    let ([p, q], [r, s], [t, u]) = (at(a[0], a[1]), at(a[2], a[3]), at(a[4], a[5]));
    [p, q, r, s, t + b[4], u + b[5]]
}
fn region_pattern(id: usize, paint: &RegionPaint, options: &VectorOutputOptions) -> String {
    let [first, last] = paint.colors;
    let mut stops = vec![(0., unit(first)), (1., unit(last))];
    if let Some((offset, middle)) = paint.middle { stops.insert(1, (offset, unit(middle))); }
    let axis = match paint.geometry {
        GradientGeometry::Linear { ends } => Axis::Linear(ends),
        GradientGeometry::Radial { center: [x, y], radii: [inner, outer] } => {
            // The ramp starts at the inner circle.
            for stop in &mut stops { stop.0 = (inner + stop.0 * (outer - inner)) / outer; }
            Axis::Radial([outer, 0., 0., outer, x, y])
        }
    };
    format!("/P{id} {}\n", pattern(axis, page_matrix(options), &stops))
}

/// The joint surface, drawn the way the document SVG draws it. Paths stay on
/// the integer grid of the fit. Groups, coverage masks and fading paints become
/// form objects that share one resource dictionary.
struct SurfaceWriter<'a> {
    output: &'a mut dyn TextOutput,
    /// Path units, as [left, top, right, bottom].
    page: [i64; 4],
    forms: Vec<String>,
    patterns: Vec<String>,
    states: String,
    named: HashMap<String, usize>,
}

const FIRST_FORM: usize = 7;

fn serialize_surface(surface: &Surface, options: &VectorOutputOptions, output: &mut dyn TextOutput) -> Result<(), VectorOutputError> {
    let page = [0, 0, i64::from(options.width), i64::from(options.height)].map(|v| v * PATH_UNITS as i64);
    let mut writer = SurfaceWriter { output, page, forms: Vec::new(), patterns: Vec::new(), states: String::new(), named: HashMap::new() };
    let content = writer.shades(&surface.0)?;
    // Patterns follow the space of the stream that names them, so the whole
    // drawing is one form and only the page scales it.
    let main = writer.form(&content, page, "");
    let SurfaceWriter { output, forms, patterns, states, .. } = writer;
    let matrix = multiply([PATH_UNITS.recip(), 0., 0., PATH_UNITS.recip(), 0., 0.], page_matrix(options));
    let scale = matrix.map(|v| svg_number(v, 9)).join(" ");
    let content = format!("q {scale} cm /F{main} Do Q");
    let names = (FIRST_FORM..FIRST_FORM + forms.len()).map(|n| format!("/F{n} {n} 0 R")).collect::<String>();
    let objects = [
        "<</Type/Catalog/Pages 2 0 R>>".to_owned(),
        "<</Type/Pages/Kids[3 0 R]/Count 1>>".to_owned(),
        format!("<</Type/Page/Parent 2 0 R/MediaBox[0 0 {} {}]/Group<</S/Transparency/CS/DeviceRGB>>/Resources 5 0 R/Contents 4 0 R>>",
            options.output_width, options.output_height),
        format!("<</Length {}>>stream\n{content}\nendstream", content.len()),
        format!("<</ProcSet[/PDF]/XObject<<{names}>>/Pattern<<{}>>/ExtGState<<{states}>>>>", patterns.concat()),
        "<</Producer(OpenVector)>>".to_owned(),
    ];
    let mut position = 0;
    let mut write = |text: &str| {
        position += text.chars().count() + text.matches('\n').count();
        output.write(text, text.ends_with('\n')).map(|()| position)
    };
    let mut offset = write(HEADER)?;
    let mut table = String::from("0000000000 65535 f\n");
    for (index, object) in objects.iter().chain(&forms).enumerate() {
        writeln!(table, "{offset:010} 00000 n").unwrap();
        offset = write(&format!("{} 0 obj\n{object}\nendobj\n", index + 1))?;
    }
    let size = 1 + objects.len() + forms.len();
    write(&format!("xref\n0 {size}\n{table}trailer\n<</Size {size}/Root 1 0 R/Info 6 0 R>>\nstartxref\n{offset}\n%%EOF\n"))?;
    Ok(())
}

fn rings_path(rings: &[Ring]) -> String {
    let mut path = String::new();
    for ring in rings {
        let [.., x, y] = *ring.last().unwrap();
        write!(path, "{x} {y} m ").unwrap();
        for [a, b, c, d, x, y] in ring { write!(path, "{a} {b} {c} {d} {x} {y} c ").unwrap(); }
        path.push_str("h ");
    }
    path
}
fn rectangle([left, top, right, bottom]: [i64; 4]) -> String { format!("{left} {top} {} {} re ", right - left, bottom - top) }

impl SurfaceWriter<'_> {
    /// The part of the page that these paths can touch.
    fn bounds<'r>(&self, rings: impl Iterator<Item = &'r Ring>) -> Option<[i64; 4]> {
        let mut hull = [i64::MAX, i64::MAX, i64::MIN, i64::MIN];
        for point in rings.flatten().flat_map(|segment| segment.as_chunks::<2>().0) {
            for axis in 0..2 {
                hull[axis] = hull[axis].min(point[axis]);
                hull[axis + 2] = hull[axis + 2].max(point[axis]);
            }
        }
        // Leave a pixel for the antialiased border.
        let margin = PATH_UNITS as i64;
        for axis in 0..2 {
            hull[axis] = (hull[axis] - margin).max(self.page[axis]);
            hull[axis + 2] = (hull[axis + 2] + margin).min(self.page[axis + 2]);
        }
        (hull[0] < hull[2] && hull[1] < hull[3]).then_some(hull)
    }
    fn form(&mut self, content: &str, bounds: [i64; 4], group: &str) -> usize {
        self.forms.push(format!("<</Type/XObject/Subtype/Form/BBox[{} {} {} {}]{group}/Resources 5 0 R/Length {}>>stream\n{content}\nendstream",
            bounds[0], bounds[1], bounds[2], bounds[3], content.len()));
        FIRST_FORM + self.forms.len() - 1
    }
    /// Composite `content` on its own, then draw it as one object.
    fn group(&mut self, content: &str, bounds: [i64; 4]) -> String {
        format!("/F{} Do ", self.form(content, bounds, "/Group<</S/Transparency/CS/DeviceRGB/I true>>"))
    }
    /// Multiply `content` by the brightness of `mask`, which starts black.
    fn masked(&mut self, content: &str, mask: &str, bounds: [i64; 4]) -> String {
        let form = self.form(mask, bounds, "/Group<</S/Transparency/CS/DeviceGray/I true>>");
        let state = self.state(&format!("<</SMask<</S/Luminosity/G {form} 0 R>>>>"));
        format!("q {state}{content}Q ")
    }
    fn state(&mut self, dictionary: &str) -> String {
        let next = self.named.len();
        let id = *self.named.entry(dictionary.to_owned()).or_insert(next);
        if id == next { write!(self.states, "/G{id} {dictionary}").unwrap(); }
        format!("/G{id} gs ")
    }
    fn faded(&mut self, content: &str, opacity: f64) -> String {
        if opacity == 1. { return content.to_owned(); }
        let state = self.state(&format!("<</ca {}>>", svg_number(opacity, 7)));
        format!("q {state}{content}Q ")
    }
    /// Select a gradient as the fill color.
    fn select<const N: usize>(&mut self, gradient: &Gradient, color: impl Fn([u8; 4]) -> [f64; N]) -> String {
        let axis = match gradient.axis {
            Axis::Linear(ends) => Axis::Linear(ends.map(|p| p.map(|v| v * PATH_UNITS))),
            Axis::Radial(disk) => Axis::Radial(disk.map(|v| v * PATH_UNITS)),
        };
        let stops: Vec<_> = gradient.stops.iter().map(|&(t, c)| (t, color(c))).collect();
        if stops.iter().all(|s| s.1 == stops[0].1) {
            return format!("{} {} ", numbers(&stops[0].1), if N == 1 { "g" } else { "rg" });
        }
        let id = self.patterns.len();
        self.patterns.push(format!("/P{id} {}", pattern(axis, [1., 0., 0., 1., 0., 0.], &stops)));
        format!("/Pattern cs /P{id} scn ")
    }
    fn gradient(&mut self, gradient: &Gradient, path: &str, bounds: [i64; 4]) -> String {
        let color = self.select(gradient, |[b, g, r, _]| unit([r, g, b]));
        let fill = format!("{color}{path}f* ");
        let alpha = gradient.stops[0].1[3];
        if gradient.stops.iter().all(|s| s.1[3] == alpha) { return self.faded(&fill, unit([alpha])[0]); }
        let mask = self.select(gradient, |[_, _, _, a]| unit([a]));
        self.masked(&fill, &format!("{mask}{}f ", rectangle(bounds)), bounds)
    }
    fn shades(&mut self, shades: &[Shade]) -> Result<String, VectorOutputError> {
        let mut content = String::new();
        for run in shades.chunk_by(|a, b| a.same_pigment(b)) {
            self.output.progress(export_progress_percent(0))?;
            let shade = &run[0];
            let Some(bounds) = self.bounds(run.iter().flat_map(|s| &s.rings)) else { continue };
            let drawn = match &shade.paint {
                ShadePaint::Mask(inside) => {
                    let inside = self.shades(inside)?;
                    let inside = self.group(&inside, bounds);
                    self.masked(&inside, &format!("1 g {}f* ", rings_path(&shade.rings)), bounds)
                }
                ShadePaint::Solid([b, g, r, a]) => {
                    let color = format!("{} rg ", numbers(&unit([*r, *g, *b])));
                    if run.len() == 1 {
                        self.faded(&format!("{color}{}f* ", rings_path(&shade.rings)), unit([*a])[0])
                    } else {
                        // Collect the coverage of faint bands first, so a
                        // viewer rounds their common color once.
                        let mut mask = String::from("1 g ");
                        for band in run {
                            let ShadePaint::Solid([.., a]) = band.paint else { unreachable!() };
                            mask.push_str(&self.faded(&format!("{}f* ", rings_path(&band.rings)), unit([a])[0]));
                        }
                        self.masked(&format!("{color}{}f ", rectangle(bounds)), &mask, bounds)
                    }
                }
                ShadePaint::Gradient(g) => self.gradient(g, &rings_path(&shade.rings), bounds),
                ShadePaint::Overprint(g) => {
                    // Equal exposure per deposit: before each new path, reduce
                    // the sum by k/(k+1). The shared inside stays opaque.
                    let page = rectangle(bounds);
                    let mut mask = String::new();
                    for (k, ring) in shade.rings.iter().enumerate() {
                        if k > 0 { mask.push_str(&self.faded(&format!("0 g {page}f "), 1. / (k + 1) as f64)); }
                        write!(mask, "1 g {}f* ", rings_path(std::slice::from_ref(ring))).unwrap();
                    }
                    let paint = self.gradient(g, &page, bounds);
                    self.masked(&paint, &mask, bounds)
                }
            };
            content.push_str(&drawn);
        }
        Ok(content)
    }
}

struct PdfWriter<'a> { output: &'a mut dyn TextOutput, formatter: ScaledOutputFormatter, position: usize,
    offsets: [usize; 9], used_alpha: [bool; 256], alpha: u8, outer_alpha: u8, alpha_floor: u8, grouped: bool, thin: bool, seam_width: Option<f64>,
    paints: Option<&'a RegionPaints>, shaded_groups: HashSet<[u8; 4]> }
impl PdfWriter<'_> {
    fn write(&mut self, text: &str) -> Result<(), VectorOutputError> {
        self.position += text.chars().count() + text.bytes().filter(|&byte| byte == b'\n').count();
        self.output.write(text, text.ends_with('\n'))
    }
    fn object(&mut self, number: usize) -> Result<(), VectorOutputError> { self.offsets[number] = self.position; self.write(&format!("{number} 0 obj\n")) }
    fn paint(&mut self) -> Result<(), VectorOutputError> { self.write(if self.thin { "b\n" } else { "f\n" }) }
}
impl VectorWriter for PdfWriter<'_> {
    type Error = VectorOutputError;
    fn progress(&mut self, percent: i32) -> Result<(), Self::Error> { self.output.progress(percent) }
    fn accept_color(&mut self, color: &[u8; 4]) -> bool { color[3] > self.alpha_floor }
    fn begin_group(&mut self, color: &[u8; 4]) -> Result<(), Self::Error> {
        // Flat same-color regions keep their compound fill. A group with
        // different paints needs independent paths, each with its own holes.
        self.grouped = !self.shaded_groups.contains(color);
        Ok(())
    }
    fn end_group(&mut self, _: &[u8; 4]) -> Result<(), Self::Error> { if self.grouped { self.paint() } else { Ok(()) } }
    fn begin_region(&mut self, id: usize, color: &[u8; 4], holes: bool) -> Result<(), Self::Error> {
        self.begin_shape(color, holes)?;
        if self.paints.is_some_and(|p| p.contains_key(&id)) {
            self.write(&format!("/Pattern CS /P{id} SCN /Pattern cs /P{id} scn\n"))?;
        }
        Ok(())
    }
    fn hides_seams(&self) -> bool { self.seam_width.is_some() }
    fn begin_seams(&mut self) -> Result<(), Self::Error> {
        // Round joins cannot spike past a narrow region.
        let Some(width) = self.seam_width else { return Ok(()) };
        self.write(&format!("{} w 1 j\n", svg_number(width, 6)))
    }
    fn confine_seams(&mut self) -> Result<(), Self::Error> {
        self.outer_alpha = self.alpha;
        self.write("q\n")
    }
    fn begin_confined(&mut self) -> Result<(), Self::Error> { self.write("W n\n") }
    fn release_seams(&mut self) -> Result<(), Self::Error> {
        self.alpha = self.outer_alpha;
        self.write("Q\n")
    }
    fn end_seam(&mut self) -> Result<(), Self::Error> { self.write("S\n") }
    fn begin_shape(&mut self, color: &[u8; 4], _: bool) -> Result<(), Self::Error> {
        let rgb = format!("{} {} {}", self.formatter.component(color[2]), self.formatter.component(color[1]), self.formatter.component(color[0]));
        self.write(&format!("{rgb} RG\n{rgb} rg\n"))?;
        if color[3] != self.alpha { self.alpha = color[3]; self.used_alpha[self.alpha as usize] = true; self.write(&format!("/Vmt{} gs\n", self.alpha))?; }
        Ok(())
    }
    fn end_shape(&mut self, _: &[u8; 4], _: bool) -> Result<(), Self::Error> {
        if self.grouped { Ok(()) } else { self.paint() }
    }
    fn line(&mut self, start: &FitNode, end: &FitNode, kind: u8) -> Result<(), Self::Error> {
        if kind != 0 { let point = self.formatter.point(start.x, start.y); self.write(&format!("{point} m\n"))?; }
        let point = self.formatter.point(end.x, end.y); self.write(&format!("{point} l\n"))
    }
    fn cubic(&mut self, curve: &[f64; 8], kind: u8, _: bool) -> Result<(), Self::Error> {
        if kind != 0 { let point = self.formatter.point(curve[0], curve[1]); self.write(&format!("{point} m\n"))?; }
        for index in [2, 4, 6] { let point = self.formatter.point(curve[index], curve[index + 1]); self.write(&format!("{point} "))?; }
        self.write("c\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contour_fitting::{FitRegion, FittedGeometry};
    use crate::paint_layers::LayerPlan;

    /// Opaque or translucent columns side by side.
    fn columns(alphas: &[u8]) -> FittedGeometry {
        let node = |x: usize, y: f64| FitNode { x: 10. * x as f64, y, kind: 0, cubic: -1 };
        let count = alphas.len();
        FittedGeometry {
            layers: Some(LayerPlan::default()), cubics: vec![], cubic_storage_slots: 0,
            nodes: (0..=count).flat_map(|x| [node(x, 0.), node(x, 20.)]).collect(),
            regions: alphas.iter().enumerate().map(|(id, &alpha)| {
                let corners = [2 * id, 2 * id + 2, 2 * id + 3, 2 * id + 1];
                let beside = [-1, if id + 1 < count { id as i64 + 1 } else { -1 }, -1, id as i64 - 1];
                FitRegion {
                    bgra: [40 * id as u8, 90, 200, alpha], pixel_count: 200, color_index: 0, parent: -1,
                    contour: corners.to_vec(), boundary: vec![],
                    edges: (0..4).map(|i| {
                        let j = (i + 1) % 4;
                        [i as i64, 0, beside[i], corners[i] as i64, corners[j] as i64, i as i64, j as i64]
                    }).collect(),
                }
            }).collect(),
        }
    }
    fn document(geometry: &FittedGeometry, layout: crate::export_options::Layout) -> String {
        let width = 10 * geometry.regions.len() as i64;
        let input = VectorOutputInput { layout, ..VectorOutputInput::new(geometry, width, 20) };
        export_painted(&input, Some(&RegionPaints::new())).unwrap().into_iter().map(char::from).collect()
    }

    #[test]
    fn a_stack_hides_each_seam_once_and_keeps_it_off_transparent_paper() {
        use crate::export_options::Layout;
        let strokes = |pdf: &str| pdf.lines().filter(|&line| line == "S").count();
        let clips = |pdf: &str| pdf.lines().filter(|&line| line == "W n").count();
        let opaque = columns(&[255, 253, 255]);
        let pdf = document(&opaque, Layout::Stacked);
        assert_eq!([strokes(&pdf), clips(&pdf)], [2, 0]);
        assert_eq!(strokes(&document(&opaque, Layout::Cutouts)), 0);
        // A drawing without seams keeps the plain line style.
        assert!(!document(&columns(&[255]), Layout::Stacked).contains(" w 1 j"));
        let pdf = document(&columns(&[255, 255, 90]), Layout::Stacked);
        assert_eq!([strokes(&pdf), clips(&pdf)], [1, 1]);
        // The clip closes one loop around both opaque columns.
        let clip = pdf.split_once("q\r\n").unwrap().1.split_once("W n").unwrap().0;
        assert_eq!([clip.matches(" m\r\n").count(), clip.matches(" l\r\n").count()], [1, 6]);
    }

    #[test]
    fn every_surface_paint_becomes_a_complete_pdf_object() {
        let square = |x: i64, y: i64, size: i64| -> Ring {
            let [x, y, s] = [x, y, size].map(|v| 16 * v);
            vec![[x, y, x + s, y, x + s, y], [x + s, y, x + s, y + s, x + s, y + s],
                [x + s, y + s, x, y + s, x, y + s], [x, y + s, x, y, x, y]]
        };
        let shade = |rings: Vec<Ring>, paint| Shade { rings, paint };
        let ramp = |alpha| Gradient { axis: Axis::Linear([[2., 0.], [18., 0.]]),
            stops: vec![(0., [200, 40, 20, alpha]), (0.4, [20, 220, 40, 255]), (0.400000001, [20, 220, 40, 255]), (1., [10, 30, 240, 255])] };
        let disk = Gradient { axis: Axis::Radial([6., 0., 0., 3., 30., 10.]),
            stops: vec![(0.5, [0, 0, 0, 255]), (1., [0, 200, 255, 255])] };
        let mut geometry = columns(&[255, 255, 255, 255]);
        geometry.layers.as_mut().unwrap().surface = Some(Surface::try_from(vec![
            shade(vec![square(0, 0, 40)], ShadePaint::Solid([230, 240, 250, 255])),
            shade(vec![square(2, 1, 16)], ShadePaint::Gradient(ramp(0))),
            shade(vec![square(22, 2, 16), square(26, 6, 6)], ShadePaint::Gradient(disk)),
            shade(vec![square(1, 12, 4)], ShadePaint::Solid([0, 0, 0, 60])),
            shade(vec![square(3, 13, 4)], ShadePaint::Solid([0, 0, 0, 60])),
            shade(vec![square(10, 11, 8), square(11, 12, 6)], ShadePaint::Overprint(ramp(255))),
            shade(vec![square(21, 12, 6)], ShadePaint::Mask(vec![
                shade(vec![square(20, 11, 5)], ShadePaint::Solid([0, 0, 255, 255])),
                shade(vec![square(24, 14, 9)], ShadePaint::Solid([255, 0, 0, 128])),
            ])),
        ]).unwrap());
        let bytes = export_pdf(&VectorOutputInput::new(&geometry, 40, 20)).unwrap();
        let pdf: String = bytes.iter().copied().map(char::from).collect();
        assert_eq!([pdf.matches("/ShadingType 2").count(), pdf.matches("/ShadingType 3").count()], [3, 1]);
        assert_eq!(pdf.matches("/SMask").count(), 4);
        // Two stops closer than the written precision make one bound.
        assert!(pdf.contains("/Bounds[.4]") && !pdf.contains("/Bounds[.4 .4]"));
        // Every table entry finds its object, and every name has a definition.
        let table = pdf.split_once("xref\r\n").unwrap().1;
        for (number, row) in table.lines().skip(2).take_while(|row| row.ends_with('n')).enumerate() {
            let offset: usize = row[..10].parse().unwrap();
            assert!(bytes[offset..].starts_with(format!("{} 0 obj", number + 1).as_bytes()), "object {}", number + 1);
        }
        let words: Vec<_> = pdf.split_whitespace().collect();
        for pair in words.windows(2).filter(|pair| ["Do", "gs", "scn"].contains(&pair[1])) {
            assert!(pdf.contains(&format!("{} <<", pair[0])) || pdf.contains(&format!("{} {} 0 R", pair[0], &pair[0][2..])), "{pair:?}");
        }
        assert_eq!(words.iter().filter(|&&w| w == "q").count(), words.iter().filter(|&&w| w == "Q").count());
    }
}
