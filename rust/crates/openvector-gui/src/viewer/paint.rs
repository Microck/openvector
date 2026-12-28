use std::sync::{Arc, Weak, mpsc};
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
pub struct Scene {
    pub shapes: Vec<Shape>,
    surface: Option<openvector::paint_layers::Surface>,
}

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
        if !include_transparent && let Some(surface) = openvector::paint_layers::surface(input.geometry, &options) {
            let mut shapes = Vec::new();
            surface.visit_rings(|ring, units| {
                let last = ring.last().unwrap();
                let mut segments = Vec::with_capacity(ring.len() + 2);
                segments.push(Segment::Move(last[4] as f64 / units, last[5] as f64 / units));
                segments.extend(ring.iter().map(|curve| Segment::Cubic(curve.map(|v| v as f64 / units))));
                segments.push(Segment::Close);
                shapes.push(Shape { color: 0x000000ff, segments, gradient: None });
            });
            return Ok(Self { shapes, surface: Some(surface.clone()) });
        }
        let mut writer = SceneWriter { scene: Self::default(), paints, include_transparent };
        walk_vector_output(input.geometry, &options, &mut writer)?;
        Ok(writer.scene)
    }
    pub fn paint(&self, bounds: Bounds<Pixels>, view: &ViewerView, paths: bool, outline: bool, window: &mut Window) {
        let at = |x: f64, y: f64| point(bounds.origin.x + px((view.origin.x + x * view.zoom) as f32),
            bounds.origin.y + px((view.origin.y + y * view.zoom) as f32));
        let passes: &[bool] = if outline {
            &[true]
        } else if self.surface.is_some() {
            if !paths {
                return;
            }
            &[true]
        } else if paths {
            &[false, true]
        } else {
            &[false]
        };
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

/// Extra picture kept on each side, as a part of the viewport. A pan inside it
/// only moves the texture. A refill is asked for when half of it is used up.
const MARGIN: f64 = 0.125;

/// A rectangle of the page in device pixels at one zoom.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Crop {
    size: [i64; 2],
    offset: [f64; 2],
    scale: f64,
    zoom: f64,
}

impl Crop {
    fn around(view: &ViewerView, scale: f32, margin: f64) -> Option<Self> {
        let scale = f64::from(scale);
        let zoom = view.zoom * scale;
        let origin = [view.origin.x, view.origin.y];
        let viewport = [view.area.width, view.area.height];
        let source = [view.image.width, view.image.height];
        let extra = viewport.map(|v| (v * scale * margin).ceil());
        // Clip on integer device pixels so that panning never stretches
        // previously sampled pixels or changes the gradient's origin.
        let offset = std::array::from_fn(|i| ((origin[i] * scale).ceil() + extra[i]).min(0.));
        let size = std::array::from_fn(|i| {
            let end = ((viewport[i] - origin[i]) * scale + extra[i]).min(source[i] * zoom);
            (end.ceil() + offset[i]) as i64
        });
        (size[0] > 0 && size[1] > 0).then_some(Self { size, offset, scale, zoom })
    }

    fn covers(&self, inner: &Self) -> bool {
        self.zoom == inner.zoom
            && (0..2).all(|i| {
                self.offset[i] >= inner.offset[i]
                    && self.size[i] as f64 - self.offset[i] >= inner.size[i] as f64 - inner.offset[i]
            })
    }
}

struct Picture {
    scene: Weak<Scene>,
    crop: Crop,
    image: Arc<gpui::RenderImage>,
}

/// Draws surfaces away from the window thread. This is a plain thread, like the
/// document worker, because GPUI's background executor shares the tab's only
/// thread in the browser build.
struct Painter {
    requests: mpsc::Sender<(Arc<Scene>, Crop)>,
    finished: mpsc::Receiver<Result<Picture, String>>,
}

impl Painter {
    fn start() -> Result<Self, String> {
        let (requests, incoming) = mpsc::channel::<(Arc<Scene>, Crop)>();
        let (outgoing, finished) = mpsc::channel();
        std::thread::Builder::new()
            .name("openvector-viewer".into())
            .spawn(move || {
                for (scene, crop) in incoming {
                    if outgoing.send(Self::draw(&scene, crop)).is_err() {
                        return;
                    }
                }
            })
            .map_err(|error| format!("Cannot start the viewer's drawing thread: {error}"))?;
        Ok(Self { requests, finished })
    }

    fn draw(scene: &Arc<Scene>, crop: Crop) -> Result<Picture, String> {
        let surface = scene.surface.as_ref().expect("only surfaces are requested");
        let [width, height] = crop.size;
        let pixels = surface.render(width, height, crop.zoom, crop.offset).map_err(|error| error.to_string())?;
        let image = crate::jobs::Bitmap { width: width as usize, height: height as usize, bgra: pixels.bgra }
            .into_render_image();
        Ok(Picture { scene: Arc::downgrade(scene), crop, image })
    }
}

/// GPUI cannot apply a path mask to a group of fills, so the engine rasterizes
/// the visible part at display resolution. The last picture stays on screen,
/// moved and scaled with the page, until the next one is ready. Only one request
/// runs at a time and the next takes the view of that moment, so views passed
/// over during a gesture are never drawn.
#[derive(Default)]
pub(crate) struct SurfaceView {
    scene: Weak<Scene>,
    shown: Option<Picture>,
    /// The last request for `scene`. A failed one is not repeated.
    asked: Option<Crop>,
    drawing: bool,
    painter: Option<Painter>,
}

impl SurfaceView {
    /// Forget the picture when its document goes away.
    pub fn clear(&mut self, retired: &mut Vec<Arc<gpui::RenderImage>>) {
        self.scene = Weak::new();
        self.asked = None;
        retired.extend(self.shown.take().map(|old| old.image));
    }

    /// Take a finished picture. True means that the window needs a repaint.
    pub fn receive(&mut self, retired: &mut Vec<Arc<gpui::RenderImage>>) -> Result<bool, String> {
        let Some(painter) = &self.painter else { return Ok(false) };
        let result = match painter.finished.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return Ok(false),
            Err(mpsc::TryRecvError::Disconnected) => {
                self.painter = None;
                self.drawing = false;
                return Err("The viewer's drawing thread stopped unexpectedly.".into());
            }
        };
        self.drawing = false;
        let picture = result?;
        // Even a picture of a replaced scene frees the painter for the current one.
        let old = if picture.scene.ptr_eq(&self.scene) { self.shown.replace(picture) } else { Some(picture) };
        retired.extend(old.map(|old| old.image));
        Ok(true)
    }

    /// Follow the document's scene and, while it is visible, ask for the pixels
    /// that the view is missing.
    pub fn update(
        &mut self,
        scene: Option<&Arc<Scene>>,
        visible: bool,
        view: &ViewerView,
        scale: f32,
        retired: &mut Vec<Arc<gpui::RenderImage>>,
    ) -> Result<(), String> {
        let received = self.receive(retired).map(|_| ());
        let Some(scene) = scene.filter(|scene| scene.surface.is_some()) else {
            self.clear(retired);
            return received;
        };
        if self.scene.as_ptr() != Arc::as_ptr(scene) {
            self.scene = Arc::downgrade(scene);
            self.asked = None;
        }
        if !visible || self.drawing {
            return received;
        }
        let [Some(_), Some(near), Some(crop)] = [0., MARGIN / 2., MARGIN].map(|m| Crop::around(view, scale, m)) else {
            return received;
        };
        let ready = self.shown.as_ref().is_some_and(|p| p.scene.ptr_eq(&self.scene) && p.crop.covers(&near));
        if ready || self.asked == Some(crop) {
            return received;
        }
        self.asked = Some(crop);
        if self.painter.is_none() {
            self.painter = Some(Painter::start()?);
        }
        // A closed channel shows up as a disconnect in the next receive.
        self.drawing = true;
        let _ = self.painter.as_ref().unwrap().requests.send((scene.clone(), crop));
        received
    }

    /// No picture of this document exists yet and its first one is on the way.
    pub fn waiting(&self) -> bool {
        self.shown.is_none() && self.drawing && self.asked.is_some()
    }

    /// Where the picture belongs in this view, even if it was drawn for another.
    fn bounds(&self, view: &ViewerView) -> Option<Bounds<Pixels>> {
        let Crop { offset: [x, y], size: [w, h], scale, zoom } = self.shown.as_ref()?.crop;
        // Exactly one once the picture matches the view.
        let stretch = view.zoom * scale / zoom;
        let length = |device: f64| device / scale * stretch;
        let near = point(px((view.origin.x - length(x)) as f32), px((view.origin.y - length(y)) as f32));
        Some(Bounds::new(near, gpui::size(px(length(w as f64) as f32), px(length(h as f64) as f32))))
    }

    pub fn element(&self, view: &ViewerView) -> Option<gpui::Img> {
        use gpui::prelude::*;
        let Bounds { origin, size } = self.bounds(view)?;
        let image = self.shown.as_ref()?.image.clone();
        Some(gpui::img(image).absolute().left(origin.x).top(origin.y).w(size.width).h(size.height))
    }
}

#[cfg(test)]
mod surface_tests {
    use super::super::geometry::{Point, Size};
    use super::*;
    use openvector::paint_layers::{Axis, Gradient, Shade, ShadePaint, Surface};

    /// A 200 x 100 page with a horizontal ramp and a disc whose edge crosses pixels.
    fn scene() -> Arc<Scene> {
        let unit = 16;
        let gradient = |stops| ShadePaint::Gradient(Gradient { axis: Axis::Linear([[0., 0.], [200., 0.]]), stops });
        let [w, h] = [200 * unit, 100 * unit];
        let page = vec![[0, 0, w, 0, w, 0], [w, 0, w, h, w, h], [w, h, 0, h, 0, h], [0, h, 0, 0, 0, 0]];
        let disc = [[121, 6, 152, 37, 152, 76], [152, 115, 121, 146, 82, 146], [43, 146, 12, 115, 12, 76], [12, 37, 43, 6, 82, 6]];
        let surface = Surface::try_from(vec![
            Shade { rings: vec![page], paint: gradient(vec![(0., [0, 50, 100, 255]), (1., [200, 50, 100, 255])]) },
            Shade {
                rings: vec![disc.map(|curve| curve.map(|v| v * unit / 2 + 5)).to_vec()],
                paint: gradient(vec![(0., [250, 20, 0, 255]), (1., [0, 220, 90, 255])]),
            },
        ])
        .unwrap();
        Arc::new(Scene { shapes: vec![], surface: Some(surface) })
    }
    fn view(zoom: f64, x: f64, y: f64) -> ViewerView {
        ViewerView {
            image: Size::new(200., 100.),
            area: Size::new(80., 60.),
            zoom,
            origin: Point::new(x, y),
            ..Default::default()
        }
    }
    /// Repaint until no drawing is under way.
    fn settle(viewer: &mut SurfaceView, scene: &Arc<Scene>, view: &ViewerView, retired: &mut Vec<Arc<gpui::RenderImage>>) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            viewer.update(Some(scene), true, view, 2., retired).unwrap();
            if !viewer.drawing {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "the picture never arrived");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    /// The pixels in the viewport, checked to sit on whole device pixels.
    fn on_screen(viewer: &SurfaceView, view: &ViewerView) -> Vec<u8> {
        let exact = Crop::around(view, 2., 0.).unwrap();
        let shown = viewer.shown.as_ref().unwrap();
        let bounds = viewer.bounds(view).unwrap();
        assert_eq!(bounds.size, gpui::size(px(shown.crop.size[0] as f32 / 2.), px(shown.crop.size[1] as f32 / 2.)));
        let at = |origin: f64, near: Pixels| (2. * origin.max(0.) - 2. * f64::from(f32::from(near))) as usize;
        let (left, top) = (at(view.origin.x, bounds.origin.x), at(view.origin.y, bounds.origin.y));
        let bytes = shown.image.as_bytes(0).unwrap();
        (top..top + exact.size[1] as usize)
            .flat_map(|y| &bytes[4 * (y * shown.crop.size[0] as usize + left)..][..4 * exact.size[0] as usize])
            .copied()
            .collect()
    }

    #[test]
    fn a_settled_view_shows_the_pixels_of_a_direct_drawing() {
        let scene = scene();
        let (mut viewer, mut retired) = (SurfaceView::default(), vec![]);
        for view in [
            view(1., -20., 3.), view(1., -23., -1.), view(1., -90., -7.), view(1., -120., -40.),
            view(0.3, 10., 15.), view(2.75, -101., -33.), view(2.75, -470., -215.), view(9.1, -800., -400.),
        ] {
            settle(&mut viewer, &scene, &view, &mut retired);
            let Crop { size: [w, h], zoom, offset, .. } = Crop::around(&view, 2., 0.).unwrap();
            let direct = scene.surface.as_ref().unwrap().render(w, h, zoom, offset).unwrap();
            assert!(on_screen(&viewer, &view) == direct.bgra, "zoom {} at {:?}", view.zoom, view.origin);
        }
    }

    #[test]
    fn a_small_pan_reuses_the_picture_and_a_zoom_stretches_it() {
        let scene = scene();
        let (mut viewer, mut retired) = (SurfaceView::default(), vec![]);
        settle(&mut viewer, &scene, &view(4., -300., -100.), &mut retired);
        let first = viewer.shown.as_ref().unwrap().image.clone();
        viewer.update(Some(&scene), true, &view(4., -304., -98.), 2., &mut retired).unwrap();
        assert!(!viewer.drawing && retired.is_empty());
        let before = viewer.bounds(&view(4., -300., -100.)).unwrap();
        assert_eq!(viewer.bounds(&view(4., -304., -98.)).unwrap().origin, before.origin + point(px(-4.), px(2.)));

        // Twice the zoom about the page origin doubles every distance from it.
        let closer = view(8., -600., -200.);
        let stretched = viewer.bounds(&closer).unwrap();
        assert_eq!((stretched.origin, stretched.size), (before.origin * 2., before.size.map(|v| v * 2.)));
        settle(&mut viewer, &scene, &closer, &mut retired);
        assert_eq!(viewer.shown.as_ref().unwrap().crop.zoom, 16.);
        assert!(retired.len() == 1 && Arc::ptr_eq(&retired[0], &first));

        viewer.update(None, true, &closer, 2., &mut retired).unwrap();
        assert!(viewer.element(&closer).is_none());
        assert_eq!(retired.len(), 2);
    }

    /// The test holds the painter's end of the channels, so it decides when a
    /// drawing finishes.
    #[test]
    fn views_passed_over_during_a_drawing_are_never_drawn() {
        let (requests, incoming) = mpsc::channel();
        let (outgoing, finished) = mpsc::channel();
        let mut viewer = SurfaceView { painter: Some(Painter { requests, finished }), ..Default::default() };
        let (old, new, mut retired) = (scene(), scene(), vec![]);
        for zoom in [1., 2., 3., 4.] {
            viewer.update(Some(&old), true, &view(zoom, 0., 0.), 2., &mut retired).unwrap();
        }
        assert!(viewer.waiting());
        let (drawn, crop) = incoming.try_recv().unwrap();
        assert_eq!(crop.zoom, 2.);
        assert!(incoming.try_recv().is_err());
        outgoing.send(Painter::draw(&drawn, crop)).unwrap();
        viewer.update(Some(&old), true, &view(4., 0., 0.), 2., &mut retired).unwrap();
        assert!(!viewer.waiting() && viewer.shown.is_some());

        // The scene changes while its last drawing runs: keep the old picture
        // and refuse the late one.
        let (drawn, crop) = incoming.try_recv().unwrap();
        assert_eq!(crop.zoom, 8.);
        viewer.update(Some(&new), true, &view(4., 0., 0.), 2., &mut retired).unwrap();
        outgoing.send(Painter::draw(&drawn, crop)).unwrap();
        assert!(viewer.receive(&mut retired).unwrap());
        assert_eq!(viewer.shown.as_ref().unwrap().crop.zoom, 2.);
        assert_eq!(retired.len(), 1);

        // A failed drawing is reported once and not repeated for the same view.
        viewer.update(Some(&new), true, &view(4., 0., 0.), 2., &mut retired).unwrap();
        assert!(Arc::ptr_eq(&incoming.try_recv().unwrap().0, &new));
        outgoing.send(Err("no memory".into())).unwrap();
        assert_eq!(viewer.update(Some(&new), true, &view(4., 0., 0.), 2., &mut retired), Err("no memory".into()));
        viewer.update(Some(&new), true, &view(4., 0., 0.), 2., &mut retired).unwrap();
        assert!(incoming.try_recv().is_err());

        // A hidden viewer draws nothing, and a closed document takes its picture along.
        viewer.update(Some(&new), false, &view(2., 0., 0.), 2., &mut retired).unwrap();
        assert!(incoming.try_recv().is_err());
        viewer.clear(&mut retired);
        assert!(viewer.element(&view(4., 0., 0.)).is_none());
        assert_eq!(retired.len(), 2);
    }
}
