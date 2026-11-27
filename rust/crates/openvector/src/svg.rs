//! SVG serialization with native stream checkpoints and alpha thresholds.
use crate::decimal_format::{fixed_decimal, stream_fixed_decimal};
use crate::fitting::FitNode;
use crate::vector_file::{collect_text, TextOutput};
use crate::vector_output::*;
use std::collections::HashMap;

pub(crate) const OPAQUE_ALPHA: u8 = 251;
pub(crate) const CUTOUT_STYLE: &str = "<style>@supports (mix-blend-mode:plus-lighter){.openvector-cutouts path{mix-blend-mode:plus-lighter}.openvector-cutouts .openvector-backing{display:none}}</style>";

pub(crate) fn additive_cutouts(options: &VectorOutputOptions, regions: usize) -> bool {
    options.shape_mode != 0 && !options.thin_stroke && regions > 1
}

pub fn export_svg(input: &VectorOutputInput<'_>) -> Result<String, VectorOutputError> {
    collect_text(|output| serialize_svg(input, output))
}

/// Editable application SVG with compact integer paths.
pub fn export_document_svg(input: &VectorOutputInput<'_>) -> Result<String, VectorOutputError> {
    collect_text(|output| crate::document_svg::serialize(input, output))
}

fn rgb(color: &[u8; 4]) -> String { format!("{:02x}{:02x}{:02x}", color[2], color[1], color[0]) }

pub fn serialize_svg(input: &VectorOutputInput<'_>, output: &mut dyn TextOutput) -> Result<(), VectorOutputError> {
    let options = read_vector_output(input, "SVG")?;
    output.write("<?xml version=\"1.0\" encoding=\"UTF-8\" ?>\n<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd\">\n", true)?;
    output.write(&format!("<svg width=\"{}pt\" height=\"{}pt\" viewBox=\"0 0 {} {}\" version=\"1.1\" xmlns=\"http://www.w3.org/2000/svg\">", options.output_width, options.output_height, options.width, options.height), false)?;
    let partition = additive_cutouts(&options, input.geometry.regions.len());
    if partition {
        // Disjoint fitted regions share an antialiased pixel. Summing their
        // premultiplied coverage preserves that pixel's opacity at any scale.
        output.write("\n", false)?;
        output.write(CUTOUT_STYLE, false)?;
        output.write("\n<g class=\"openvector-cutouts\" style=\"isolation:isolate\">", false)?;
    }
    let mut writer = SvgWriter { output, thin: options.thin_stroke, coordinates: HashMap::new(), point: String::new() };
    walk_vector_output(input.geometry, &options, &mut writer)?;
    if partition { writer.output.write("\n</g>", false)?; }
    writer.output.write("\n</svg>\n", true)
}

struct SvgWriter<'a> {
    output: &'a mut dyn TextOutput,
    thin: bool,
    coordinates: HashMap<u64, String>,
    point: String,
}
impl SvgWriter<'_> {
    fn path(&mut self, color: &[u8; 4], attributes: &str) -> Result<(), VectorOutputError> {
        self.output.write("\n", true)?;
        let rgb = rgb(color);
        self.output.write(&format!("<path{attributes} fill=\"#{rgb}\""), false)?;
        if self.thin { self.output.write(&format!(" stroke=\"#{rgb}\" stroke-width=\"0.09375\""), false)?; }
        let opacity = if color[3] >= OPAQUE_ALPHA { "1.00".into() } else { fixed_decimal(color[3] as f64 * (1.0 / 255.0), 2) };
        self.output.write(&format!(" opacity=\"{opacity}\" d=\""), false)
    }
    fn write_point(&mut self, prefix: &str, x: f64, y: f64) -> Result<(), VectorOutputError> {
        self.point.clear();
        self.point.push_str(prefix);
        for value in [x, y] {
            let key = if value == 0.0 { 0 } else { value.to_bits() };
            let coordinate = self.coordinates.entry(key).or_insert_with(|| stream_fixed_decimal(value, 2));
            self.point.push(' ');
            self.point.push_str(coordinate);
        }
        self.output.write(&self.point, false)
    }
}
impl VectorWriter for SvgWriter<'_> {
    type Error = VectorOutputError;
    fn progress(&mut self, percent: i32) -> Result<(), Self::Error> { self.output.progress(percent) }
    fn accept_color(&mut self, color: &[u8; 4]) -> bool { color[3] > 10 }
    fn cutout_backing_alpha(&self) -> Option<u8> { (!self.thin).then_some(OPAQUE_ALPHA) }
    fn begin_group(&mut self, color: &[u8; 4]) -> Result<(), Self::Error> {
        self.output.write("\n", true)?;
        self.output.write(&format!("<g id=\"#{}{:02x}\">", rgb(color), color[3]), false)
    }
    fn end_group(&mut self, _: &[u8; 4]) -> Result<(), Self::Error> {
        self.output.write("\n", true)?; self.output.write("</g>", false)
    }
    fn begin_shape(&mut self, color: &[u8; 4], _: bool) -> Result<(), Self::Error> {
        self.path(color, "")
    }
    fn begin_cutout_backing(&mut self, color: &[u8; 4]) -> Result<(), Self::Error> {
        self.path(color, " class=\"openvector-backing\"")
    }
    fn end_shape(&mut self, _: &[u8; 4], _: bool) -> Result<(), Self::Error> { self.output.write(" Z\" />", false) }
    fn line(&mut self, start: &FitNode, end: &FitNode, kind: u8) -> Result<(), Self::Error> {
        if kind != 0 { self.write_point(" M", start.x, start.y)?; }
        self.write_point(" L", end.x, end.y)
    }
    fn cubic(&mut self, curve: &[f64; 8], kind: u8, _: bool) -> Result<(), Self::Error> {
        if kind != 0 { self.write_point(" M", curve[0], curve[1])?; }
        self.output.write(" C", false)?;
        for index in [2, 4, 6] { self.write_point("", curve[index], curve[index + 1])?; }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contour_fitting::{FitRegion, FittedGeometry};
    use crate::export_options::Layout;

    #[test]
    fn cutout_backing_preserves_hidden_and_translucent_descendants() {
        let mut geometry = FittedGeometry {
            cubic_storage_slots: 0,
            cubics: vec![],
            nodes: vec![],
            regions: vec![],
        };
        for (layer, bgra) in [[0, 0, 255, 255], [0, 255, 0, 255], [255, 0, 0, 255]].into_iter().enumerate() {
            let lo = layer as f64 * 2.0;
            let hi = 12.0 - lo;
            let base = geometry.nodes.len();
            let parent = layer as i32 - 1;
            geometry.nodes.extend([(lo, lo), (hi, lo), (hi, hi), (lo, hi)].map(|(x, y)| {
                FitNode { x, y, kind: 0, cubic: -1 }
            }));
            geometry.regions.push(FitRegion {
                bgra, pixel_count: 1, color_index: layer as i32, parent,
                contour: (base..base + 4).collect(),
                boundary: vec![],
                edges: (0..4).map(|index| {
                    let next = (index + 1) % 4;
                    [index as i64, 0, parent as i64, (base + index) as i64, (base + next) as i64, index as i64, next as i64]
                }).collect(),
            });
        }
        fn render(geometry: &FittedGeometry, hidden_regions: &[i64]) -> String {
            let mut input = VectorOutputInput::new(geometry, 12, 12);
            input.layout = Layout::Cutouts;
            input.hidden_regions = hidden_regions;
            export_svg(&input).unwrap()
        }
        let nested = render(&geometry, &[]);
        assert_eq!(nested.matches("<path ").count(), 5);
        assert_eq!(nested.matches("class=\"openvector-backing\"").count(), 2);
        for layout in [Layout::Stacked, Layout::Cutouts, Layout::GroupedCutouts] {
            for thin in [false, true] {
                let mut input = VectorOutputInput::new(&geometry, 12, 12);
                input.layout = layout;
                input.thin_stroke = thin;
                let svg = export_svg(&input).unwrap();
                assert_eq!(svg.contains("mix-blend-mode:plus-lighter"), layout != Layout::Stacked && !thin);
            }
        }
        assert_eq!(render(&geometry, &[2]).matches("<path ").count(), 2);
        for (region, area) in geometry.regions.iter_mut().zip([80, 48, 16]) {
            region.pixel_count = area;
        }
        let document = |g: &FittedGeometry, hidden: &[i64]| {
            let mut input = VectorOutputInput::new(g, 12, 12);
            input.layout = Layout::GroupedCutouts;
            input.output_size = Some((48, 12));
            input.hidden_regions = hidden;
            export_document_svg(&input).unwrap()
        };
        let page = document(&geometry, &[]);
        assert!(page.contains(r##"<rect width="12" height="12" fill="#8e551c"/>"##));
        assert!(!page.contains("<g class=\"openvector-backing\">"));
        assert!(!document(&geometry, &[2]).contains("<rect"));
        geometry.nodes[0].x = 1.0;
        assert!(!document(&geometry, &[]).contains("<rect"));
        geometry.nodes[0].x = 0.0;
        geometry.regions[2].bgra[3] = 128;
        assert!(!document(&geometry, &[]).contains("<rect"));
        assert_eq!(render(&geometry, &[]).matches("<path ").count(), 3);
    }
}
