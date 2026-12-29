//! Lower paints may extend beneath later opaque paints. Keep their visible
//! partition as the edit geometry, including when an occluding paint is hidden.
//!
//! An unedited image can also support one continuous surface. A gradient
//! explains changes along one axis. Otherwise estimate the ink and lighting
//! on each exposed paint before tracing its boundary. Only use the complete
//! stack when it predicts the input better than the editable partition.
use crate::{contour_fitting::FittedGeometry, image_resize::OwnedImage};
use serde::{Deserialize, Serialize};

#[path = "paint-contour.rs"]
mod contour;
pub(crate) use contour::ellipse;
#[path = "paint-illumination.rs"]
mod illumination;
#[path = "paint-ink.rs"]
mod ink;
#[path = "paint-light.rs"]
mod light;
#[path = "paint-ramp.rs"]
mod ramp;
#[path = "paint-spectrum.rs"]
mod spectrum;
#[path = "paint-tones.rs"]
pub(crate) mod tones;

/// A closed ring of cubic handles and endpoints on the export grid.
/// The last endpoint is the first anchor, shared by both incident spans.
pub type Ring = Vec<[i64; 6]>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Shade {
    pub rings: Vec<Ring>,
    pub paint: ShadePaint,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ShadePaint {
    Solid([u8; 4]),
    Gradient(Gradient),
    /// Each ring deposits another fraction of the same opaque pigment.
    Overprint(Gradient),
    /// Composite the children first, then apply the outer coverage once.
    Mask(Vec<Shade>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Gradient {
    pub axis: Axis,
    pub stops: Vec<(f64, [u8; 4])>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Axis {
    Linear([[f64; 2]; 2]),
    /// A unit disk mapped into source coordinates by an affine transform.
    Radial([f64; 6]),
}

impl Shade {
    fn solid(rings: Vec<Ring>, color: [u8; 4]) -> Self {
        Self { rings, paint: ShadePaint::Solid(color) }
    }
    fn gradient(rings: Vec<Ring>, gradient: Gradient) -> Self {
        Self { rings, paint: ShadePaint::Gradient(gradient) }
    }
    /// Translucent layers of one color. Only their transmittances multiply.
    pub(crate) fn same_pigment(&self, next: &Self) -> bool {
        matches!((&self.paint, &next.paint), (ShadePaint::Solid(p), ShadePaint::Solid(q))
            if p[3] < 255 && q[3] < 255 && p[..3] == q[..3])
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaintLayer {
    pub region: usize,
    pub support: PaintSupport,
    pub covers: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PaintSupport {
    Rectangle([usize; 4]),
    Outline,
}

/// The regional stack remains editable. Its joint surface is valid for the
/// complete visible image only, never for a cutout or individual region.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LayerPlan {
    pub stack: Vec<PaintLayer>,
    pub surface: Option<Surface>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Vec<Shade>")]
pub struct Surface(pub(crate) Vec<Shade>);

impl TryFrom<Vec<Shade>> for Surface {
    type Error = &'static str;
    fn try_from(shades: Vec<Shade>) -> Result<Self, Self::Error> {
        if !valid(&shades) {
            return Err("A painted surface needs closed paths and finite gradients.");
        }
        Ok(Self(shades))
    }
}

impl Surface {
    /// Number of ring coordinate units per source pixel.
    pub const UNITS_PER_PIXEL: f64 = crate::curve_coverage::PATH_UNITS;

    /// Expose the exact boundaries to the viewer's path overlay.
    pub fn visit_rings(&self, mut visit: impl FnMut(&[[i64; 6]], f64)) {
        fn walk(shades: &[Shade], visit: &mut impl FnMut(&[[i64; 6]], f64)) {
            for shade in shades {
                for ring in &shade.rings {
                    visit(ring, crate::curve_coverage::PATH_UNITS);
                }
                if let ShadePaint::Mask(group) = &shade.paint {
                    walk(group, visit);
                }
            }
        }
        walk(&self.0, &mut visit);
    }
}

/// Only an intact, stacked image can reuse its fitted lighting.
pub fn surface<'a>(g: &'a FittedGeometry, o: &crate::vector_output::VectorOutputOptions) -> Option<&'a Surface> {
    if o.shape_mode != 0 || o.thin_stroke || o.hidden_size != 0 {
        return None;
    }
    g.layers.as_ref()?.surface.as_ref()
}

/// A page-wide total can trade a small mark for slightly better shading. Where
/// the surface paints smoothly, a miss of a whole tone step is a missing mark.
/// Its own edges may miss by more, because their position is only estimated.
/// An edge along the image border shows no far side, so leave the border out.
fn loses_mark(source: &OwnedImage, painted: &[u8]) -> bool {
    let (w, h) = (source.width, source.height);
    let (from, to) = (source.bgra.as_chunks::<4>().0, painted.as_chunks::<4>().0);
    // Rounding alone bends three equal steps by up to two levels.
    let straight = |i: usize| {
        [1, w, w + 1, w - 1].into_iter().all(|d| {
            (0..4).all(|k| (i32::from(to[i - d][k]) + i32::from(to[i + d][k]) - 2 * i32::from(to[i][k])).abs() <= 3)
        })
    };
    (2..h.saturating_sub(2)).flat_map(|y| (2..w.saturating_sub(2)).map(move |x| y * w + x)).any(|i| {
        (0..4).any(|k| f64::from(from[i][k].abs_diff(to[i][k])) > spectrum::STEP)
            && [i - w, i, i + w].into_iter().all(|row| (row - 1..=row + 1).all(straight))
    })
}

fn valid(shades: &[Shade]) -> bool {
    !shades.is_empty()
        && shades.iter().all(|s| {
            !s.rings.is_empty()
                && s.rings.iter().all(|r| {
                    !r.is_empty() && r.iter().flatten().all(|q| q.unsigned_abs() < crate::document_svg::GRID_LIMIT)
                })
                && match &s.paint {
                    ShadePaint::Mask(inside) => valid(inside),
                    ShadePaint::Solid(_) => true,
                    ShadePaint::Gradient(g) | ShadePaint::Overprint(g) => {
                        let opaque = g.stops.iter().all(|(_, color)| color[3] == 255);
                        g.stops.len() >= 2
                            && (opaque || matches!(s.paint, ShadePaint::Gradient(_)))
                            && g.stops.iter().all(|(t, _)| (0.0..=1.0).contains(t))
                            && g.stops.windows(2).all(|p| p[0].0 <= p[1].0)
                            && match g.axis {
                                Axis::Linear([a, b]) => a != b && a.into_iter().chain(b).all(f64::is_finite),
                                Axis::Radial(q) => q.iter().all(|v| v.is_finite()) && q[0] * q[3] != q[1] * q[2],
                            }
                    }
                }
        })
}

fn tint_cost(image: &OwnedImage, weighted_specks: f64, mean_variance: f64) -> f64 {
    if mean_variance == 0. || weighted_specks == 0. {
        return 0.;
    }
    // Scale the cost to the two error sums using pixels near a color
    // change. Extra flat paper should not make a speck more expensive.
    let pixels = image.bgra.as_chunks::<4>().0;
    let active = (0..pixels.len())
        .filter(|&i| tones::adjacent(i, image.width, pixels.len()).any(|j| pixels[i] != pixels[j]))
        .count();
    // Each speck is weighted by the excess tone steps in its paint.
    // A JPEG block mean covers 64 pixels. Each error sum measures
    // six channels per pixel (RGB on each of two mattes).
    let energy = weighted_specks * 64. * mean_variance;
    energy * 6. * 6. * active as f64
}

/// Compare the complete layered prediction with the calibrated partition.
/// Both residuals include the two mattes used by the existing paint fit.
/// `mean_variance` is the rounding variance of a JPEG block mean, or zero without recovery.
pub(crate) fn fit_surface(
    image: &OwnedImage,
    partition_error: f64,
    mean_variance: f64,
    cancel: &std::sync::atomic::AtomicBool,
) -> Option<Surface> {
    use std::sync::atomic::Ordering;
    if partition_error <= 0. || cancel.load(Ordering::Relaxed) || !spectrum::simple_colors(image) {
        return None;
    }
    let (shades, cost) = if let Some(scene) = ramp::render(image, cancel) {
        (scene, 0.)
    } else if cancel.load(Ordering::Relaxed) || !spectrum::supported(image) {
        return None;
    } else if let Some(scene) = illumination::glaze::render(image, cancel) {
        (scene, 0.)
    } else {
        let mut substrate = image.clone();
        let ink = ink::lift(&mut substrate, cancel);
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let fields = spectrum::separate(&substrate, mean_variance)?;
        let (mut shades, weighted_specks) = tones::render(fields, image.width, cancel)?;
        shades.extend(ink);
        (shades, tint_cost(image, weighted_specks, mean_variance))
    };
    if cost >= partition_error || cancel.load(Ordering::Relaxed) {
        return None;
    }
    let surface = Surface::try_from(shades).ok()?;
    let out = surface.render(image.width as i64, image.height as i64, 1., [0.; 2]).ok()?;
    if loses_mark(image, &out.bgra) {
        return None;
    }
    let pixels = out.bgra.as_chunks::<4>().0.iter().map(|&[b, g, r, a]| [r, g, b, a].map(f32::from));
    (crate::region_gradient::drawing_error(image, pixels) < partition_error - cost).then_some(surface)
}

pub(crate) fn plan(
    image: &OwnedImage,
    labels: &[i32],
    contours: &FittedGeometry,
) -> Vec<PaintLayer> {
    let (width, height) = (image.width, image.height);
    let mut bounds = vec![[width, height, 0, 0]; contours.regions.len()];
    let mut source_opaque = vec![true; contours.regions.len()];
    for (i, &id) in labels.iter().enumerate() {
        source_opaque[id as usize] &= image.bgra[4 * i + 3] == 255;
        let b = &mut bounds[id as usize];
        let (x, y) = (i % width, i / width);
        b[0] = b[0].min(x);
        b[1] = b[1].min(y);
        b[2] = b[2].max(x + 1);
        b[3] = b[3].max(y + 1);
    }
    let mut inner = vec![Vec::new(); bounds.len()];
    let mut adjacent = vec![Vec::new(); bounds.len()];
    for (id, face) in contours.regions.iter().enumerate() {
        if let Ok(parent) = usize::try_from(face.parent) {
            inner[parent].push(id);
        }
        for edge in &face.edges {
            if let Ok(other) = usize::try_from(edge[2]) {
                adjacent[id].push(other);
                adjacent[other].push(id);
            }
        }
    }
    for neighbors in &mut adjacent {
        neighbors.sort_unstable();
        neighbors.dedup();
    }
    let mut visited = vec![usize::MAX; bounds.len()];
    let mut order: Vec<_> = (0..bounds.len()).collect();
    order.sort_by_key(|&id| std::cmp::Reverse(contours.regions[id].pixel_count));
    let mut underneath = vec![false; bounds.len()];
    let mut marks = vec![usize::MAX; bounds.len()];
    let mut layers = Vec::new();
    for id in order {
        let face = &contours.regions[id];
        if face.bgra[3] != 255
            || (face.edges.len() <= 4 && inner[id].is_empty())
            || face.pixel_count == 0
        {
            continue;
        }
        // Include the source pixels on either side of the fitted edge. The
        // extended perimeter must be covered by paint that can still go on top.
        let [x0, y0, x1, y1] = bounds[id];
        let b = [
            x0.saturating_sub(1),
            y0.saturating_sub(1),
            (x1 + 1).min(width),
            (y1 + 1).min(height),
        ];
        let mut covers = Vec::new();
        let mut valid = true;
        'pixels: for y in b[1]..b[3] {
            for x in b[0]..b[2] {
                let i = y * width + x;
                let other = labels[i] as usize;
                if underneath[other]
                    || contours.regions[other].bgra[3] != 255
                    || image.bgra[4 * i + 3] != 255
                {
                    valid = false;
                    break 'pixels;
                }
                if other != id && marks[other] != id {
                    marks[other] = id;
                    covers.push(other);
                }
            }
        }
        // A depth group tiles the entire previous surface. Moving part of an
        // upper face would leave its other borders in the wrong group.
        valid &= covers.iter().all(|&other| {
            let [x, y, right, bottom] = bounds[other];
            x >= b[0] && right <= b[2] && y >= b[1] && bottom <= b[3]
        });
        let support = if valid {
            PaintSupport::Rectangle(b)
        } else {
            // The outer fitted silhouette can bridge an enclosed component
            // even when the enclosing rectangle would cross the image edge.
            covers.clear();
            let mut pending = inner[id].clone();
            while let Some(front) = pending.pop() {
                if front == id || visited[front] == id {
                    continue;
                }
                visited[front] = id;
                let [left, top, right, bottom] = bounds[front];
                if underneath[front]
                    || !source_opaque[front]
                    || contours.regions[front].bgra[3] != 255
                    || left == 0
                    || top == 0
                    || right == width
                    || bottom == height
                {
                    covers.clear();
                    break;
                }
                covers.push(front);
                pending.extend(adjacent[front].iter().copied());
            }
            PaintSupport::Outline
        };
        if !covers.is_empty() {
            underneath[id] = true;
            layers.push(PaintLayer {
                region: id,
                support,
                covers,
            });
        }
    }
    layers
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contours::{extract_contours, ContourInput};

    fn fitted(graph: &crate::contours::Geometry) -> FittedGeometry {
        use crate::contour_fitting::{fit_contours, FittingParameters};
        fit_contours(
            graph,
            &FittingParameters {
                stat_thresh_initial: 1.,
                stat_thresh_final: 1.,
                max_iterations: 1.,
            },
            None,
        )
        .unwrap()
    }
    #[test]
    fn blank_margins_do_not_raise_the_cost_of_tint_specks() {
        let dot = |size| {
            let mut bgra = vec![255; 4 * size * size];
            let center = 4 * (size / 2 * size + size / 2);
            bgra[center..center + 3].fill(0);
            OwnedImage { width: size, height: size, bgra }
        };
        let cost = tint_cost(&dot(3), 1., 1.);
        assert!(cost > 0.);
        assert_eq!(tint_cost(&dot(35), 1., 1.), cost);
        assert_eq!(tint_cost(&dot(3), 1., 0.), 0.);
    }

    #[test]
    fn fit_a_gradient_on_clear_paper_using_both_mattes() {
        let w = 48;
        let mut picture = OwnedImage { width: w, height: w, bgra: Vec::new() };
        for i in 0..w * w {
            let (x, y) = (i % w, i / w);
            let ink = (8..40).contains(&x) && (7..41).contains(&y);
            let bgr = [42 + 2 * x as u8, 87, 252 - 3 * x as u8];
            picture.bgra.extend(if ink { [bgr[0], bgr[1], bgr[2], 255] } else { [0; 4] });
        }
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let shade = fit_surface(&picture, f64::INFINITY, 0., &cancel).unwrap();
        let image = shade.render(48, 48, 1., [0.; 2]).unwrap();
        assert!(image.has_alpha);
        assert_eq!(&image.bgra[0..4], &[0; 4]);
        let k = 4 * (18 * w + 20);
        assert_eq!(&image.bgra[k..k + 4], &picture.bgra[k..k + 4]);
        assert!(fit_surface(&picture, 0., 0., &cancel).is_none());
    }

    #[test]
    fn a_small_mark_on_a_lit_page_outweighs_smoother_shading() {
        let size = 96;
        let lit_page = |mark: fn(usize, usize) -> bool| OwnedImage {
            width: size,
            height: size,
            bgra: (0..size * size)
                .flat_map(|i| {
                    let (x, y) = (i % size, i / size);
                    let light = 230. - 80. * (x as f64 + 29.).hypot(y as f64 - 115.) / size as f64;
                    let v = light.round() as u8 - if mark(x, y) { 60 } else { 0 };
                    [v, v, v, 255]
                })
                .collect(),
        };
        let running = std::sync::atomic::AtomicBool::new(false);
        assert!(fit_surface(&lit_page(|_, _| false), f64::INFINITY, 0., &running).is_some());
        let marks: [(&str, fn(usize, usize) -> bool); 4] = [
            ("line", |x, y| y == 53 && (54..66).contains(&x)),
            ("dot", |x, y| x.abs_diff(59) + y.abs_diff(53) < 3),
            ("cross", |x, y| (x == 59 && y.abs_diff(53) < 5) || (y == 53 && x.abs_diff(59) < 5)),
            ("line at the border", |x, y| y == 53 && x > 88),
        ];
        for (name, mark) in marks {
            // Declining leaves the mark to the editable partition.
            let Some(surface) = fit_surface(&lit_page(mark), f64::INFINITY, 0., &running) else { continue };
            let painted = surface.render(size as i64, size as i64, 1., [0.; 2]).unwrap();
            let gray = |x: usize, y: usize| i32::from(painted.bgra[4 * (y * size + x)]);
            let depth: Vec<_> = (0..size * size)
                .map(|i| (i % size, i / size))
                .filter(|&(x, y)| mark(x, y))
                .map(|(x, y)| gray(x, y - 5) - gray(x, y))
                .collect();
            assert!(depth.iter().sum::<i32>() > 45 * depth.len() as i32, "{name}: {depth:?}");
        }
    }

    #[test]
    fn an_edge_along_the_image_border_is_not_a_mark() {
        let size = 16;
        let painted = vec![255; 4 * size * size];
        let darkened = |x: usize, y: usize| {
            let mut bgra = painted.clone();
            bgra[4 * (y * size + x)..][..3].fill(200);
            OwnedImage { width: size, height: size, bgra }
        };
        assert!(!loses_mark(&darkened(8, 0), &painted));
        assert!(loses_mark(&darkened(8, 2), &painted));
    }

    #[test]
    fn filtered_hatching_does_not_establish_a_smooth_paint() {
        use crate::image_preparation::filter_prepared_image;
        let size = 64;
        let original = OwnedImage {
            width: size,
            height: size,
            bgra: (0..size * size)
                .flat_map(|i| {
                    let v = (16 + 3 * (i % size) + 6 * ((i / size) % 2)) as u8;
                    [v, v, v, 255]
                })
                .collect(),
        };
        let filtered = filter_prepared_image(original.clone(), 1, 2).unwrap();
        assert!(!spectrum::supported(&original));
        assert!(spectrum::supported(&filtered));
        let running = std::sync::atomic::AtomicBool::new(false);
        assert!(fit_surface(&original, f64::INFINITY, 0., &running).is_none());
    }

    fn two_regions() -> FittedGeometry {
        let graph = extract_contours(&ContourInput {
            width: 3.,
            height: 2.,
            indices: &[0, 1, 1, 0, 1, 1],
            counts: &[2, 4],
            color_indices: &[0, 1],
            palette: &[0., 0., 1., 1., 1., 1., 1., 1.],
            anti_alias: Some(false),
        })
        .unwrap();
        fitted(&graph)
    }

    #[test]
    fn one_pigment_rounds_once_without_crossing_another_paint() {
        let fold = |rgb, alpha| Shade::solid(vec![tones::canvas(3, 2)], [rgb, 82, 195, alpha]);
        let layers = vec![fold(112, 9), fold(112, 17), fold(115, 64), fold(112, 24), fold(112, 255)];
        let mut geometry = two_regions();
        geometry.layers = Some(LayerPlan { stack: vec![], surface: Some(Surface::try_from(layers).unwrap()) });
        let svg = crate::svg::export_document_svg(&crate::vector_output::VectorOutputInput::new(&geometry, 3, 2)).unwrap();
        assert_eq!(svg.matches("<mask ").count(), 1);
        assert_eq!(svg.matches("#c35270").count(), 3);
        assert_eq!(svg.matches("#c35273").count(), 1);
        let mask = svg.split_once("<mask ").unwrap().1.split_once("</mask>").unwrap().0;
        assert_eq!(mask.matches("<path ").count(), 2);
        assert_eq!(mask.matches("opacity=").count(), 2);
    }

    #[test]
    fn shades_follow_stacked_visibility_and_leave_cutouts_intact() {
        use crate::export_options::Layout;
        use crate::svg::export_document_svg;
        use crate::vector_output::VectorOutputInput;
        let mut geometry = two_regions();
        let patch = Shade {
            paint: ShadePaint::Solid([0x70, 0x52, 0xc3, 255]),
            rings: vec![vec![
                [0, 0, 48, 0, 48, 0],
                [48, 0, 48, 32, 48, 32],
                [48, 32, 0, 32, 0, 32],
                [0, 32, 0, 0, 0, 0],
            ]],
        };
        geometry.layers = Some(LayerPlan { stack: vec![], surface: Some(Surface::try_from(vec![patch]).unwrap()) });
        let mut input = VectorOutputInput::new(&geometry, 3, 2);
        let full = export_document_svg(&input).unwrap();
        assert!(full.contains("#c35270"), "{full}");
        assert_eq!(full.matches("<path ").count(), 1);
        for removed in [&[0], &[1]] {
            input.hidden_regions = removed;
            let single = export_document_svg(&input).unwrap();
            assert!(!single.contains("#c35270"));
            assert!(single.contains("<path "));
        }
        input.hidden_regions = &[];
        input.layout = Layout::Cutouts;
        assert!(!export_document_svg(&input).unwrap().contains("#c35270"));
    }

    fn square(inner_alpha: u8) -> Vec<PaintLayer> {
        let labels: Vec<i64> = (0..100)
            .map(|i| i64::from((3..7).contains(&(i % 10)) && (3..7).contains(&(i / 10))))
            .collect();
        let palette = [1., 1., 1., 1., 0., 0., 0., f64::from(inner_alpha) / 255.];
        let graph = extract_contours(&ContourInput {
            width: 10.,
            height: 10.,
            indices: &labels,
            counts: &[84, 16],
            color_indices: &[0, 1],
            palette: &palette,
            anti_alias: Some(true),
        })
        .unwrap();
        let bgra = labels
            .iter()
            .flat_map(|&id| {
                if id == 0 {
                    [255; 4]
                } else {
                    [0, 0, 0, inner_alpha]
                }
            })
            .collect();
        let image = OwnedImage {
            width: 10,
            height: 10,
            bgra,
        };
        plan(
            &image,
            &labels.into_iter().map(|id| id as i32).collect::<Vec<_>>(),
            &fitted(&graph),
        )
    }

    #[test]
    fn fully_covered_canvas_can_be_one_lower_paint() {
        let layers = square(255);
        assert_eq!(
            layers,
            vec![PaintLayer {
                region: 0,
                support: PaintSupport::Rectangle([0, 0, 10, 10]),
                covers: vec![1]
            }]
        );
    }

    #[test]
    fn opaque_ring_uses_its_own_outline_on_transparent_paper() {
        let labels: Vec<i64> = (0..121)
            .map(|i| {
                let radius = (i % 11_i64 - 5).abs() + (i / 11_i64 - 5).abs();
                if radius > 4 {
                    0
                } else if radius > 1 {
                    1
                } else {
                    2
                }
            })
            .collect();
        let counts = [0, 1, 2].map(|id| labels.iter().filter(|&&v| v == id).count() as i64);
        let graph = extract_contours(&ContourInput {
            width: 11.,
            height: 11.,
            indices: &labels,
            counts: &counts,
            color_indices: &[0, 1, 2],
            palette: &[0., 0., 0., 0., 1., 1., 1., 1., 0., 0., 0., 1.],
            anti_alias: Some(true),
        })
        .unwrap();
        let pixels = labels
            .iter()
            .flat_map(|&id| graph.regions[id as usize].bgra)
            .collect();
        let source = OwnedImage {
            width: 11,
            height: 11,
            bgra: pixels,
        };
        let labels = labels.into_iter().map(|id| id as i32).collect::<Vec<_>>();
        assert_eq!(
            plan(&source, &labels, &fitted(&graph)),
            vec![PaintLayer {
                region: 1,
                support: PaintSupport::Outline,
                covers: vec![2],
            }]
        );
    }

    #[test]
    fn equal_paints_share_a_path_each_side_of_a_cutout() {
        use crate::svg::export_document_svg;
        use crate::vector_output::VectorOutputInput;
        let graph = extract_contours(&ContourInput {
            width: 3.,
            height: 2.,
            indices: &[0, 1, 2, 0, 1, 2],
            counts: &[2, 2, 2],
            color_indices: &[0, 1, 0],
            palette: &[0., 0., 1., 1., 0., 0., 0., 0.],
            anti_alias: Some(false),
        }).unwrap();
        let mut geometry = fitted(&graph);
        geometry.layers = Some(LayerPlan::default());
        let output = export_document_svg(&VectorOutputInput::new(&geometry, 3, 2)).unwrap();
        assert_eq!(output.matches("<path ").count(), 1);
        assert!(output.contains("ZM"), "{output}");
        assert_eq!(geometry.regions.len(), 3);
        let paint = crate::region_gradient::RegionPaint {
            geometry: crate::region_gradient::GradientGeometry::Linear {
                ends: [[0., 0.], [3., 2.]],
            },
            colors: [[0, 0, 255], [0, 255, 0]],
            middle: vec![],
        };
        let paints = [(0, paint.clone()), (2, paint)].into_iter().collect();
        let svg = crate::vector_file::collect_text(|out| crate::document_svg::serialize_painted(
            &VectorOutputInput::new(&geometry, 3, 2), Some(&paints), out,
        )).unwrap();
        assert_eq!(svg.matches("<linearGradient ").count(), 1);
        assert_eq!(svg.matches("fill=\"url(#p0)\"").count(), 1);
        assert!(svg.contains("ZM"));
        geometry.regions[0].bgra[3] = 165;
        geometry.regions[2].bgra[3] = 166;
        let mut input = VectorOutputInput::new(&geometry, 3, 2);
        let svg = export_document_svg(&input).unwrap();
        assert_eq!(svg.matches(r#"opacity=".65""#).count(), 1);
        assert!(svg.contains("ZM"));
        input.hidden_regions = &[2];
        let hidden = export_document_svg(&input).unwrap();
        assert_eq!(hidden.matches(r#"opacity=".65""#).count(), 1);
        assert!(!hidden.contains("ZM"));
    }

    #[test]
    fn translucent_interior_exposes_the_lower_boundary() {
        assert!(square(180).is_empty());
    }

    #[test]
    fn only_a_complete_surface_can_be_loaded_into_a_layer_plan() {
        let paper = Shade::solid(vec![tones::canvas(24, 18)], [40, 10, 20, 255]);
        let surface = Surface::try_from(vec![paper.clone()]).unwrap();
        let layers = LayerPlan { stack: vec![], surface: Some(surface) };
        let saved = serde_json::to_value(&layers).unwrap();
        assert_eq!(serde_json::from_value::<LayerPlan>(saved.clone()).unwrap(), layers);
        let mut bad = saved;
        bad["surface"][0]["rings"][0] = serde_json::json!([]);
        assert!(serde_json::from_value::<LayerPlan>(bad).is_err());
        let mut missing = paper;
        missing.paint = ShadePaint::Mask(Vec::new());
        assert!(Surface::try_from(vec![missing]).is_err());
    }

    #[test]
    fn adjoining_gradients_have_one_edge_through_the_frame() {
        let w = 64;
        for (vertical, spread) in [(true, 1), (false, 1), (true, 4), (false, 4)] {
            let mut image = OwnedImage { width: w, height: w, bgra: Vec::new() };
            for i in 0..w * w {
                let (x, y) = (i % w, i / w);
                let axis = if vertical { y } else { x };
                let tone = if x < 48 { 20 + x / spread } else { 216 - axis / spread } as u8;
                image.bgra.extend([tone, tone, tone, 255]);
            }
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let surface = fit_surface(&image, f64::INFINITY, 0., &cancel).unwrap();
            assert_eq!(surface.0.len(), 2);
            for s in &surface.0 {
                let ShadePaint::Gradient(paint) = &s.paint else {
                    panic!("expected continuous color");
                };
                assert_eq!(paint.stops.len(), 2);
            }
            let a = contour::coverage(&surface.0[1].rings, w, w);
            for (i, &v) in a.iter().enumerate() {
                let expected = if i % w < 48 { 0. } else { 1. };
                assert!((v - expected).abs() <= 1. / crate::curve_coverage::PATH_UNITS, "{i} {v}");
            }
            let out = surface.render(w as i64, w as i64, 1., [0.; 2]).unwrap();
            for (c, &v) in image.bgra.iter().zip(&out.bgra) {
                assert!(v.abs_diff(*c) <= 1);
            }
        }
    }
}
