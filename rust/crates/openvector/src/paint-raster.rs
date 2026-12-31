//! Render the same ordered fills used in the stacked SVG. The source fit,
//! bitmap export and zoomed view all use document-space paint coordinates.
use super::{Outline, RasterError, RasterImage, Window, coverage_spans, divide255, fail, image_size};
use crate::{
    curve_coverage::PATH_UNITS,
    paint_layers::{Axis, Gradient, Ring, Shade, ShadePaint},
};

impl Gradient {
    pub(crate) fn at(&self, x: f64, y: f64) -> [u8; 4] {
        let t = match self.axis {
            Axis::Linear([[x0, y0], [x1, y1]]) => {
                let (u, v) = (x1 - x0, y1 - y0);
                ((x - x0) * u + (y - y0) * v) / (u * u + v * v)
            }
            Axis::Radial([a, b, c, d, tx, ty]) => {
                let (u, v) = (x - tx, y - ty);
                let (p, q, r) = (d * u - c * v, a * v - b * u, (a * d - b * c).abs());
                // Beyond either side of the transformed unit square the
                // radius already exceeds all stops.
                if p.abs().max(q.abs()) >= r {
                    return self.stops.last().unwrap().1;
                }
                libm::hypot(p, q) / r
            }
        };
        let i = self.stops.partition_point(|s| s.0 <= t);
        if i == 0 {
            return self.stops[0].1;
        }
        let (s, p) = self.stops[i - 1];
        let Some(&(e, q)) = self.stops.get(i) else { return p };
        let u = (t - s) / (e - s);
        std::array::from_fn(|j| {
            if p[j] == q[j] { p[j] } else { (f64::from(p[j]) * (1. - u) + f64::from(q[j]) * u).round() as u8 }
        })
    }
}

// Both input buffers are premultiplied. Apply a mask to the completed
// group once, so that another tint does not widen the outside edge.
fn blend(dst: &mut [u8; 4], src: &[u8; 4], cover: u8) {
    if cover == 255 && src[3] == 255 {
        *dst = *src;
        return;
    }
    if src[3] == 0 {
        return;
    }
    let amount = u32::from(cover);
    let inverse = 255 - divide255(u32::from(src[3]) * amount);
    for (a, &b) in dst.iter_mut().zip(src) {
        *a = (divide255(u32::from(b) * amount) + divide255(u32::from(*a) * inverse)) as u8;
    }
}

// Tiles of one paint level divide the pixels on their common edge. Add their
// premultiplied shares, but no more than the pixel still holds, because the
// scan converter rounds the coverage of each tile by itself.
fn share(dst: &mut [u8; 4], src: &[u8; 4], cover: u8) {
    if cover == 255 && src[3] == 255 {
        *dst = *src;
        return;
    }
    let amount = u32::from(cover.min(255 - dst[3]));
    for (a, &b) in dst.iter_mut().zip(src) {
        *a += divide255(u32::from(b) * amount) as u8;
    }
}

#[derive(Clone, Copy)]
struct View {
    width: usize,
    height: usize,
    zoom: f64,
    offset: [f64; 2],
}
impl View {
    fn outline(&self, rings: &[Ring]) -> Outline {
        let mut path = Outline::default();
        for ring in rings {
            let last = ring.last().unwrap();
            let point = |u: i64, v: i64| {
                [0, 1].map(|i| {
                    let coord = [u, v][i] as f64 / PATH_UNITS;
                    // Round half steps in the same direction on both sides of the viewport origin.
                    ((coord * self.zoom + self.offset[i]) * 64. + 0.5).floor() as i32
                })
            };
            path.points.push(point(last[4], last[5]));
            path.tags.push(1);
            for &[a, b, c, d, x, y] in ring {
                path.points.extend([point(a, b), point(c, d), point(x, y)]);
                path.tags.extend([2, 2, 1]);
            }
            path.contours.push(path.tags.len() as i32 - 1);
        }
        path
    }

    /// `mix` puts a premultiplied color with some coverage on a pixel of `dst`.
    fn draw(
        &self,
        dst: &mut [[u8; 4]],
        shades: &[Shade],
        mix: impl Fn(&mut [u8; 4], &[u8; 4], u8) + Copy,
    ) -> Result<(), RasterError> {
        let mut pool = 8192;
        for s in shades {
            let mut path = self.outline(&s.rings);
            let [left, top, right, bottom] = path.bounds();
            let (x, y) = (left.max(0), top.max(0));
            let (end_x, end_y) = (right.min(self.width as i32), bottom.min(self.height as i32));
            if end_x <= x || end_y <= y {
                continue;
            }
            // The scan converter chooses how to split a cubic in local fixed
            // coordinates. Keep that origin at the whole path even when panning.
            let window =
                Window { bounds: [right - left, bottom - top], clip: [x - left, y - top, end_x - left, end_y - top] };
            let (w, h) = ((end_x - x) as usize, (end_y - y) as usize);
            let start = |row: usize| (y as usize + row) * self.width + x as usize;
            let crop = Self {
                width: w,
                height: h,
                zoom: self.zoom,
                offset: [self.offset[0] - x as f64, self.offset[1] - y as f64],
            };
            let mut group = Vec::new();
            if let ShadePaint::Mask(children) = &s.paint {
                group = vec![[0; 4]; w * h];
                crop.draw(&mut group, children, blend)?;
            }
            if let ShadePaint::Overprint(g) = &s.paint {
                // The repeated deposits have the same pigment. Only the
                // accumulated amount of ink changes from one pass to the next.
                let mut ink = vec![0.; w * h];
                let mut cover = vec![0; w * h];
                let frame = Self { offset: [self.offset[0] - left as f64, self.offset[1] - top as f64], ..*self };
                for (k, ring) in s.rings.iter().enumerate() {
                    let stroke = frame.outline(std::slice::from_ref(ring));
                    cover.fill(0);
                    for run in coverage_spans(window, &stroke, true, &mut pool, |_| {})? {
                        let j = run.y as usize * w + run.x as usize;
                        cover[j..j + run.len as usize].fill(run.coverage);
                    }
                    // Match the nested SVG opacity groups, including the
                    // attenuation in cells that only earlier layers cover.
                    for (v, &amount) in ink.iter_mut().zip(&cover) {
                        let t = f64::from(amount) / 255.;
                        *v = t + (1. - t) * k as f64 / (k + 1) as f64 * *v;
                    }
                }
                for (i, &v) in ink.iter().enumerate() {
                    if v > 0. {
                        let j = start(i / w) + i % w;
                        mix(&mut dst[j], &crop.sample(g, i % w, i / w), (255. * v).round() as u8);
                    }
                }
                continue;
            }
            for point in &mut path.points {
                point[0] = point[0].saturating_sub(64 * left);
                point[1] = point[1].saturating_sub(64 * top);
            }
            // The mask describes one application of the tint. A partial
            // coverage map from an exhausted scan pool carries no extra ink.
            for span in coverage_spans(window, &path, true, &mut pool, |_| {})? {
                let (x, y) = (span.x as usize, span.y as usize);
                let first = start(y) + x;
                let pixels = &mut dst[first..first + span.len as usize];
                let alpha = span.coverage;
                match &s.paint {
                    ShadePaint::Solid(p) if p[3] == 255 && alpha == 255 => pixels.fill(*p),
                    ShadePaint::Solid(p) => {
                        let color = premultiply(*p);
                        for pixel in pixels {
                            mix(pixel, &color, alpha);
                        }
                    }
                    ShadePaint::Mask(_) => {
                        for (pixel, src) in pixels.iter_mut().zip(&group[y * w + x..]) {
                            mix(pixel, src, alpha);
                        }
                    }
                    ShadePaint::Gradient(g) => {
                        for (k, pixel) in pixels.iter_mut().enumerate() {
                            mix(pixel, &crop.sample(g, x + k, y), alpha);
                        }
                    }
                    ShadePaint::Overprint(_) => unreachable!(),
                }
            }
        }
        Ok(())
    }
    fn sample(&self, g: &Gradient, x: usize, y: usize) -> [u8; 4] {
        let pos = |n: usize, k: usize| (n as f64 + 0.5 - self.offset[k]) / self.zoom;
        premultiply(g.at(pos(x, 0), pos(y, 1)))
    }
}
fn premultiply(p: [u8; 4]) -> [u8; 4] {
    super::premultiply(p).map(|v| v as u8)
}

impl crate::paint_layers::Surface {
    /// Rasterize a viewport directly from the curves in source coordinates.
    pub fn render(&self, width: i64, height: i64, zoom: f64, offset: [f64; 2]) -> Result<RasterImage, RasterError> {
        self.render_levels(&[], width, height, zoom, offset)
    }

    /// Each index starts a level of disjoint tiles. Any preceding shades use
    /// normal paint order. Composite a level only after its tiles have shared
    /// the edge pixels, as in the isolated groups in the SVG.
    pub fn render_levels(
        &self,
        levels: &[usize],
        width: i64,
        height: i64,
        zoom: f64,
        offset: [f64; 2],
    ) -> Result<RasterImage, RasterError> {
        if !levels.is_sorted() || levels.last().is_some_and(|&last| last > self.0.len()) {
            return fail("Paint levels must start in order within the surface.");
        }
        render_shades(&self.0, levels, width, height, zoom, offset)
    }
}

fn render_shades(
    shades: &[Shade],
    levels: &[usize],
    width: i64,
    height: i64,
    zoom: f64,
    offset: [f64; 2],
) -> Result<RasterImage, RasterError> {
    if !(zoom.is_finite() && zoom > 0. && offset.into_iter().all(f64::is_finite)) {
        return fail("A viewport needs positive scale and finite translation.");
    }
    let pixels = image_size(width, height).map_err(|e| RasterError(e.0))?;
    if width > 32767 || height > 32767 {
        return fail("Raster dimensions exceed the current scan converter range.");
    }
    let mut bgra = vec![0; 4 * pixels];
    let view = View { width: width as usize, height: height as usize, zoom, offset };
    let page = bgra.as_chunks_mut::<4>().0;
    view.draw(page, &shades[..levels.first().copied().unwrap_or(shades.len())], blend)?;
    let mut group = Vec::new();
    for (i, &start) in levels.iter().enumerate() {
        let tiles = &shades[start..levels.get(i + 1).copied().unwrap_or(shades.len())];
        // The bottom level can share pixels directly on the empty page.
        if start == 0 {
            view.draw(page, tiles, share)?;
            continue;
        }
        if tiles.len() < 2 {
            view.draw(page, tiles, blend)?;
            continue;
        }
        group.clear();
        group.resize(pixels, [0; 4]);
        view.draw(&mut group, tiles, share)?;
        for (pixel, src) in page.iter_mut().zip(&group) {
            blend(pixel, src, 255);
        }
    }
    let has_alpha = bgra.as_chunks::<4>().0.iter().any(|p| p[3] != 255);
    Ok(RasterImage { width, height, bgra, has_alpha })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paint_layers::tones::canvas;
    #[test]
    fn translucent_tints_never_open_holes_in_an_opaque_background() {
        for alpha in 0..=255 {
            for cover in 0..=255 {
                let mut dst = [255; 4];
                blend(&mut dst, &[alpha; 4], cover);
                assert_eq!(dst, [255; 4], "alpha {alpha}, coverage {cover}");
            }
        }
    }
    #[test]
    fn intersect_two_lit_paths_before_painting_their_common_edge() {
        let sheet = vec![canvas(4, 2)];
        let half = sheet.iter().map(|r| r.iter().map(|q| q.map(|x| x - 8)).collect()).collect();
        let image = render_shades(
            &[
                Shade { rings: sheet.clone(), paint: ShadePaint::Solid([10, 20, 30, 255]) },
                Shade {
                    rings: half,
                    paint: ShadePaint::Mask(vec![
                        Shade { rings: sheet.clone(), paint: ShadePaint::Solid([210, 220, 230, 255]) },
                        Shade {
                            rings: sheet.clone(),
                            paint: ShadePaint::Gradient(Gradient {
                                axis: Axis::Linear([[0.5, 0.], [3.5, 0.]]),
                                stops: vec![(0., [0, 0, 0, 0]), (1., [0, 0, 0, 255])],
                            }),
                        },
                    ]),
                },
            ],
            &[],
            4,
            2,
            1.,
            [0.; 2],
        )
        .unwrap();
        assert_eq!(&image.bgra[0..4], &[210, 220, 230, 255]);
        // The last pixel on the first row is half opaque black over the paper.
        assert_eq!(&image.bgra[12..16], &[5, 10, 15, 255]);
    }
    #[test]
    fn zoom_and_translation_leave_the_gradient_in_paper_coordinates() {
        let paint =
            Gradient { axis: Axis::Radial([0., 2., -4., 0., 6., 2.]), stops: vec![(0., [10; 4]), (1., [210; 4])] };
        assert_eq!(paint.at(6., 2.), [10; 4]);
        assert_eq!(paint.at(8., 2.), [110; 4]);
        assert_eq!(paint.at(6., 3.), [110; 4]);
        let shapes = [Shade { rings: vec![canvas(12, 6)], paint: ShadePaint::Gradient(paint) }];
        let full = render_shades(&shapes, &[], 24, 12, 2., [0., 0.]).unwrap();
        let crop = render_shades(&shapes, &[], 4, 2, 2., [-10., -2.]).unwrap();
        assert_eq!(&full.bgra[4 * 58..4 * 62], &crop.bgra[..16]);
    }

    #[test]
    fn panning_across_a_curve_preserves_its_pixel_coverage() {
        let arc = [
            [121, 6, 152, 37, 152, 76],
            [152, 115, 121, 146, 82, 146],
            [43, 146, 12, 115, 12, 76],
            [12, 37, 43, 6, 82, 6],
        ];
        let ring = arc.into_iter().map(|curve| curve.map(|x| x * PATH_UNITS as i64)).collect();
        let ink = [Shade { rings: vec![ring], paint: ShadePaint::Solid([0, 0, 0, 255]) }];
        let page = render_shades(&ink, &[], 166, 148, 1., [0., 0.]).unwrap();
        let crop = render_shades(&ink, &[], 75, 60, 1., [-80., -9.]).unwrap();
        for (y, row) in crop.bgra.chunks_exact(75 * 4).enumerate() {
            let at = 4 * (166 * (9 + y) + 80);
            assert_eq!(row, &page.bgra[at..at + row.len()], "row {y}");
        }
    }

    #[test]
    fn expanding_the_scan_pool_applies_a_translucent_tint_once() {
        let w = 1024;
        let mut rings = vec![canvas(w, 257)];
        // The bottom band requires more than the initial 8 KiB scan pool.
        // Earlier bands can have flushed coverage before the retry.
        for x in (0..w).step_by(2) {
            let mut strip = canvas(1, 2);
            for curve in &mut strip {
                for xy in curve.as_chunks_mut::<2>().0 {
                    xy[0] += x as i64 * PATH_UNITS as i64;
                    xy[1] += 257 * PATH_UNITS as i64;
                }
            }
            rings.push(strip);
        }
        let tint = Shade { rings, paint: ShadePaint::Solid([255, 0, 0, 128]) };
        let raster = render_shades(&[tint], &[], w as i64, 259, 1., [0.; 2]).unwrap();
        assert_eq!(&raster.bgra[..4], &[128, 0, 0, 128]);
        assert_eq!(&raster.bgra[257 * w * 4..257 * w * 4 + 8], &[128, 0, 0, 128, 0, 0, 0, 0]);
    }
}
