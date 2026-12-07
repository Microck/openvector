//! PDF 1.4 output with single-byte header, CRLF offsets and alpha resources.
use crate::fitting::FitNode;
use crate::region_gradient::{GradientGeometry, RegionPaint, RegionPaints};
use crate::vector_file::TextOutput;
use crate::vector_output::*;
use std::collections::HashSet;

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
    // A fitted document owns its paint table even when every region has a flat fill.
    // Raw geometry exports retain the recorded native PDF visibility rule.
    let alpha_floor = if paints.is_some() { 0 } else { 10 };
    let paints = paints.filter(|p| !options.thin_stroke && !p.is_empty());
    let visible_paints = || paints.into_iter().flatten().filter(|(id,_)|
        is_output_region_visible(options.hidden_size, &options.hidden_words, **id));
    let shaded_groups = visible_paints().map(|(&id,_)| input.geometry.regions[id].bgra).collect();
    let mut writer = PdfWriter { output, formatter: ScaledOutputFormatter::new(&options), position: 0,
        offsets: [0; 9], used_alpha: [false; 256], alpha: 255, alpha_floor, grouped: false, thin: options.thin_stroke,
        radial_matrix: format!("{:.9} 0 0 {:.9} 0 {} cm ", f64::from(options.output_width)/f64::from(options.width), -f64::from(options.output_height)/f64::from(options.height),options.output_height), paints, shaded_groups, shading: None };
    writer.write("%PDF-1.4\n%\u{c7}\u{ec}\u{8f}\u{a2}\n")?;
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
        if resources.is_empty() { resources.push_str("/Shading <<\n"); }
        resources.push_str(&pdf_shading(id, paint, &options));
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
fn pdf_shading(id: usize, paint: &RegionPaint, options: &VectorOutputOptions) -> String {
    let rgb = |c: [u8; 3]| c.map(|b| format!("{:.6}",f64::from(b)/255.)).join(" ");
    let ramp = |first, last| format!("<</FunctionType 2 /Domain [0 1] /C0 [{}] /C1 [{}] /N 1>>", rgb(first), rgb(last));
    let [first, last] = paint.colors;
    let function = match paint.middle {
        None => ramp(first, last),
        Some((offset, middle)) => format!(
            "<</FunctionType 3 /Domain [0 1] /Functions [{} {}] /Bounds [{offset:.7}] /Encode [0 1 0 1]>>",
            ramp(first, middle), ramp(middle, last)
        ),
    };
    let function = format!("/Function {function} /Extend [true true]");
    let [[x, y], [u, v]] = match paint.geometry {
        GradientGeometry::Linear { ends } => ends,
        GradientGeometry::Radial { center:[x,y], radii:[inner,outer] } =>
            return format!("/P{id} <</ShadingType 3 /ColorSpace /DeviceRGB /Coords [{x:.4} {y:.4} {inner:.4} {x:.4} {y:.4} {outer:.4}] {function}>>\n"),
    };
    let sx = f64::from(options.output_width) / f64::from(options.width);
    let sy = f64::from(options.output_height) / f64::from(options.height);
    // Under unequal scales the color isolines transform with the inverse
    // transpose. The new axis must stay perpendicular to those isolines.
    let (dx, dy) = (u-x, v-y);
    let (nx, ny) = (dx/sx, -dy/sy);
    let length = (dx*dx+dy*dy)/(nx*nx+ny*ny);
    let (x0, y0) = (x*sx, (f64::from(options.height)-y)*sy);
    let (x1, y1) = (x0+nx*length, y0+ny*length);
    format!("/P{id} <</ShadingType 2 /ColorSpace /DeviceRGB /Coords [{x0:.4} {y0:.4} {x1:.4} {y1:.4}] {function}>>\n")
}
struct PdfWriter<'a> { output: &'a mut dyn TextOutput, formatter: ScaledOutputFormatter, position: usize,
    offsets: [usize; 9], used_alpha: [bool; 256], alpha: u8, alpha_floor: u8, grouped: bool, thin: bool,
    paints: Option<&'a RegionPaints>, shaded_groups: HashSet<[u8; 4]>, shading: Option<(usize, bool)>, radial_matrix: String }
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
        self.shading = self.paints.and_then(|p| p.get(&id)).map(|p| (id, matches!(p.geometry,GradientGeometry::Radial {..})));
        self.begin_shape(color, holes)
    }
    fn begin_shape(&mut self, color: &[u8; 4], _: bool) -> Result<(), Self::Error> {
        let rgb = format!("{} {} {}", self.formatter.component(color[2]), self.formatter.component(color[1]), self.formatter.component(color[0]));
        self.write(&format!("{rgb} RG\n{rgb} rg\n"))?;
        if color[3] != self.alpha { self.alpha = color[3]; self.used_alpha[self.alpha as usize] = true; self.write(&format!("/Vmt{} gs\n", self.alpha))?; }
        Ok(())
    }
    fn end_shape(&mut self, _: &[u8; 4], _: bool) -> Result<(), Self::Error> {
        if let Some((id, radial)) = self.shading.take() { let matrix=if radial {self.radial_matrix.as_str()} else {""};
            self.write(&format!("q W n {matrix}/P{id} sh Q\n")) }
        else if self.grouped { Ok(()) } else { self.paint() }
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
