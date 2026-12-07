//! Lower paints may extend beneath later opaque paints. Keep their visible
//! partition as the edit geometry, including when an occluding paint is hidden.
use crate::{contour_fitting::FittedGeometry, image_resize::OwnedImage};
use serde::{Deserialize, Serialize};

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
    Joined { front: usize },
}

/// A pair sharing one continuous interface has an outer loop made of the
/// two complementary arcs. Corner junctions and their fitted positions survive.
fn outside_arc(n: usize, other: usize, neighbor: impl Fn(usize) -> i64) -> Option<(usize, usize)> {
    let shared = |i| neighbor(i) == other as i64;
    let mut starts = (0..n).filter(|&i| !shared(i) && shared((i + n - 1) % n));
    let start = starts.next()?;
    if starts.next().is_some() {
        return None;
    }
    let len = (0..n).take_while(|i| !shared((start + i) % n)).count();
    Some((start, len))
}

pub(crate) fn joined_arcs(
    faces: &[crate::contour_fitting::FitRegion],
    base: usize,
    front: usize,
) -> Option<[(usize, usize, usize); 2]> {
    let arc = |id: usize, other| {
        let edges = &faces[id].edges;
        let (start, len) = outside_arc(edges.len(), other, |i| edges[i][2])?;
        Some((id, start, len))
    };
    let a = arc(base, front)?;
    let b = arc(front, base)?;
    let ends = |(id, start, len): (usize, usize, usize)| {
        let e = &faces[id].edges;
        (e[start][3], e[(start + len - 1) % e.len()][4])
    };
    let (u, v) = ends(a);
    // Every retained arm must meet at the original two junctions. The union
    // must cost fewer edges than drawing the base in its visible partition.
    (ends(b) == (v, u) && a.2 + b.2 < faces[base].edges.len()).then_some([a, b])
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
    let opaque_neighbors: Vec<_> = contours
        .regions
        .iter()
        .map(|f| {
            f.edges.iter().all(|edge| {
                usize::try_from(edge[2])
                    .is_ok_and(|r| contours.regions[r].bgra[3] == 255 && source_opaque[r])
            })
        })
        .collect();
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
        let mut support = if valid {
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
        if covers.is_empty() && inner[id].is_empty() {
            let mut best = None;
            for &front in &adjacent[id] {
                let upper = &contours.regions[front];
                if underneath[front]
                    || !inner[front].is_empty()
                    || !source_opaque[front]
                    || upper.bgra[3] != 255
                    || !opaque_neighbors[front]
                {
                    continue;
                }
                let Some([base_arc, top_arc]) = joined_arcs(&contours.regions, id, front) else {
                    continue;
                };
                let saved = face.edges.len() - base_arc.2 - top_arc.2;
                if saved > 0 && best.is_none_or(|(score, _)| saved > score) {
                    best = Some((saved, front));
                }
            }
            if let Some((_, front)) = best {
                support = PaintSupport::Joined { front };
                covers.push(front);
            }
        }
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
    fn joined_faces_keep_the_two_exterior_arcs_and_their_junctions() {
        use crate::contour_fitting::FitRegion;
        let face = |boundary: &[(i64, i64, i64)]| FitRegion {
            bgra: [255; 4],
            pixel_count: 1,
            color_index: 0,
            parent: -1,
            contour: vec![],
            boundary: vec![],
            edges: boundary
                .iter()
                .map(|&(from, to, other)| [0, 0, other, from, to, 0, 0])
                .collect(),
        };
        let a = face(&[(0, 1, 1), (1, 2, 1), (2, 3, 1), (3, 4, -1), (4, 0, -1)]);
        let b = face(&[(3, 2, 0), (2, 1, 0), (1, 0, 0), (0, 5, -1), (5, 3, -1)]);
        let mut faces = vec![a, b];
        assert_eq!(joined_arcs(&faces, 0, 1), Some([(0, 3, 2), (1, 3, 2)]));
        faces[1].edges[4][4] = 6;
        assert!(joined_arcs(&faces, 0, 1).is_none());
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
        geometry.layers = Some(vec![]);
        let output = export_document_svg(&VectorOutputInput::new(&geometry, 3, 2)).unwrap();
        assert_eq!(output.matches("<path ").count(), 1);
        assert!(output.contains("ZM"), "{output}");
        assert_eq!(geometry.regions.len(), 3);
        let paint = crate::region_gradient::RegionPaint {
            geometry: crate::region_gradient::GradientGeometry::Linear {
                ends: [[0., 0.], [3., 2.]],
            },
            colors: [[0, 0, 255], [0, 255, 0]],
            middle: None,
        };
        let paints = [(0, paint), (2, paint)].into_iter().collect();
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
}
