use openvector::region_gradient::{GradientGeometry, RegionPaint, RegionPaints};
use gpui::{Background, linear_gradient, linear_color_stop,Bounds, Pixels, PathBuilder, Window, point, px, rgba};
use openvector::{fitting::FitNode, vector_output::{VectorOutputInput, VectorOutputError, VectorWriter, read_vector_output, walk_vector_output}};
use super::geometry::ViewerView;

#[derive(Clone, Debug, PartialEq)]
pub enum Segment {
    Move(f64, f64), Line(f64, f64), Cubic([f64; 6]), Close,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    pub color: u32,
    pub segments: Vec<Segment>,
    pub gradient: Option<Box<RegionPaint>>,
}
#[derive(Default, Clone, Debug)]
pub struct Scene { pub shapes: Vec<Shape> }

struct SceneWriter<'a> {
    scene: Scene,
    paints: Option<&'a RegionPaints>,
    include_transparent: bool,
}
impl Scene {
    pub fn from_output(input: &VectorOutputInput<'_>, paints: &RegionPaints) -> Result<Self, VectorOutputError> {
        Self::collect(input, Some(paints), false)
    }
    /// Removed-region outlines include alpha-zero regions, unlike the filled scene.
    pub fn from_removed_output(input: &VectorOutputInput<'_>) -> Result<Self, VectorOutputError> {
        Self::collect(input, None, true)
    }
    fn collect(input: &VectorOutputInput<'_>, paints: Option<&RegionPaints>, include_transparent: bool) -> Result<Self, VectorOutputError> {
        let options = read_vector_output(input, "Viewer")?;
        let mut writer = SceneWriter { scene: Self::default(), paints, include_transparent };
        walk_vector_output(input.geometry, &options, &mut writer)?;
        Ok(writer.scene)
    }
    pub fn paint(&self, bounds: Bounds<Pixels>, view: &ViewerView, paths: bool, outline: bool, window: &mut Window) {
        let at = |x: f64, y: f64| point(bounds.origin.x + px((view.origin.x + x * view.zoom) as f32),
            bounds.origin.y + px((view.origin.y + y * view.zoom) as f32));
        let passes = [outline, true];
        let passes = &passes[..if paths && !outline { 2 } else { 1 }];
        for shape in &self.shapes {
            for stroke in passes {
                let mut builder = if *stroke { PathBuilder::stroke(px(1.0)) } else { PathBuilder::fill() };
                if outline { builder = builder.dash_array(&[px(4.0), px(3.0)]); }
                for segment in &shape.segments {
                    match *segment {
                        Segment::Move(x, y) => builder.move_to(at(x, y)),
                        Segment::Line(x, y) => builder.line_to(at(x, y)),
                        Segment::Cubic(p) => builder.cubic_bezier_to(at(p[4], p[5]), at(p[0], p[1]), at(p[2], p[3])),
                        Segment::Close => builder.close(),
                    }
                }
                let Ok(path) = builder.build() else { continue };
                if !*stroke && let Some(paint) = shape.gradient.as_deref() {
                    let clip = path.bounds.intersect(&window.content_mask().bounds);
                    if clip.size.width > px(0.) && clip.size.height > px(0.) {
                        let background = match paint.geometry {
                            GradientGeometry::Linear { ends } => linear_path_gradient(paint, shape.color as u8, ends.map(|[x,y]| at(x,y)), clip),
                            GradientGeometry::Radial { center: [x,y], radii } =>
                                radial_path_gradient(paint, shape.color as u8, at(x,y), radii, view.zoom, clip),
                        };
                        window.paint_path(path, background);
                    }
                    continue;
                }
                let color = if outline { 0xf87171ff } else if *stroke { 0x000000ff } else { shape.color };
                window.paint_path(path, rgba(color));
            }
        }
    }
}
impl VectorWriter for SceneWriter<'_> {
    type Error = VectorOutputError;
    fn accept_color(&mut self, bgra: &[u8; 4]) -> bool { self.include_transparent || bgra[3] != 0 }
    fn begin_shape(&mut self, bgra: &[u8; 4], _: bool) -> Result<(), Self::Error> {
        self.scene.shapes.push(Shape { color: u32::from_be_bytes([bgra[2], bgra[1], bgra[0], bgra[3]]), segments: Vec::new(), gradient: None });
        Ok(())
    }
    fn begin_region(&mut self, region: usize, bgra: &[u8; 4], holes: bool) -> Result<(), Self::Error> {
        self.begin_shape(bgra, holes)?;
        self.scene.shapes.last_mut().unwrap().gradient = self.paints.and_then(|p| p.get(&region)).copied().map(Box::new);
        Ok(())
    }
    fn end_shape(&mut self, _: &[u8; 4], _: bool) -> Result<(), Self::Error> {
        self.scene.shapes.last_mut().expect("writer shape opened").segments.push(Segment::Close);
        Ok(())
    }
    fn line(&mut self, start: &FitNode, end: &FitNode, kind: u8) -> Result<(), Self::Error> {
        let segments = &mut self.scene.shapes.last_mut().expect("writer shape opened").segments;
        if kind != 0 {
            if !segments.is_empty() { segments.push(Segment::Close); }
            segments.push(Segment::Move(start.x, start.y));
        }
        segments.push(Segment::Line(end.x, end.y));
        Ok(())
    }
    fn cubic(&mut self, p: &[f64; 8], kind: u8, _: bool) -> Result<(), Self::Error> {
        let segments = &mut self.scene.shapes.last_mut().expect("writer shape opened").segments;
        if kind != 0 {
            if !segments.is_empty() { segments.push(Segment::Close); }
            segments.push(Segment::Move(p[0], p[1]));
        }
        segments.push(Segment::Cubic([p[2], p[3], p[4], p[5], p[6], p[7]]));
        Ok(())
    }
}

// GPUI projects screen positions onto an aspect-adjusted axis centered on the
// clipped path bounds. Invert that projection so zooming, panning and clipping
// leave the two paint stops fixed to their document positions.
fn linear_path_gradient(paint: &RegionPaint, alpha: u8, ends: [gpui::Point<Pixels>; 2], clip: Bounds<Pixels>) -> Background {
    let (w,h) = (f32::from(clip.size.width), f32::from(clip.size.height));
    let axis = ends[1] - ends[0];
    let (dx,dy) = (f32::from(axis.x),f32::from(axis.y));
    let angle = (dy/h).atan2(dx/w).to_degrees() + 90.;
    let len = dx.hypot(dy);
    let extent = if dx.abs() > dy.abs() { w } else { h };
    let stops = std::array::from_fn::<_,2,_>(|i| {
        let delta = ends[i] - clip.center();
        let t = 0.5 + (f32::from(delta.x)*dx + f32::from(delta.y)*dy)/(extent*len);
        paint_stop(paint.colors[i], alpha,t)
    });
    let gradient = linear_gradient(angle, stops[0], stops[1]);
    match paint.middle {
        Some((offset, rgb)) => gradient.with_middle_stop(rgba(u32::from_be_bytes([rgb[0], rgb[1], rgb[2], alpha])), offset as f32),
        None => gradient,
    }
}

fn paint_stop([r,g,b]: [u8;3], alpha: u8, position: f32) -> gpui::LinearColorStop {
    linear_color_stop(rgba(u32::from_be_bytes([r,g,b,alpha])),position)
}

fn radial_path_gradient(paint: &RegionPaint, alpha: u8, center: gpui::Point<Pixels>, radii: [f64;2], zoom: f64, clip: Bounds<Pixels>) -> Background {
    let offset = center - clip.origin;
    let width = f32::from(clip.size.width);
    let center = [f32::from(offset.x) / width, f32::from(offset.y) / f32::from(clip.size.height)];
    let stops = std::array::from_fn(|i| paint_stop(paint.colors[i], alpha, (zoom * radii[i]) as f32 / width));
    gpui::radial_gradient(center, stops)
}
