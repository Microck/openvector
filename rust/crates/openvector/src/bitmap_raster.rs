//! Port of `src/bitmap-raster.mjs`: render fills and one-pixel square-capped
//! edges to owned premultiplied BGRA with the reference FreeType coverage.

mod gray_raster;
#[path = "paint-raster.rs"]
mod paint_raster;
mod square_stroke;

use crate::contour_fitting::FittedGeometry;
use crate::export_options::Layout;
use crate::fitting::FitNode;
use crate::region_gradient::{RegionPaint, RegionPaints};
use crate::vector_output::{
    read_vector_output, reverse_cubic_points, walk_vector_output, VectorOutputInput, VectorWriter,
};
use std::collections::HashMap;
use crate::pixel_input::image_size;
use gray_raster::{Outline, Span, Window, ROTTEN_GLYPH};
use std::fmt;

/// Rendering failure carrying the reference error message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RasterError(pub String);

impl fmt::Display for RasterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(&self.0) }
}

impl std::error::Error for RasterError {}

fn fail<T>(message: impl Into<String>) -> Result<T, RasterError> { Err(RasterError(message.into())) }

/// One path command; coordinates are `[x, y]` pairs (`C` holds three pairs).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PathCommand { M([f64; 2]), L([f64; 2]), C([f64; 6]), Z }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FillRule { #[default] EvenOdd, Nonzero }

/// A filled path, or a cosmetic one-pixel stroke of one M followed by one L/C.
#[derive(Debug, Clone, PartialEq)]
pub struct RasterPath {
    pub color: [u8; 4],
    pub fill_rule: FillRule,
    pub stroke: bool,
    pub commands: Vec<PathCommand>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RasterInput<'a> {
    pub width: i64,
    pub height: i64,
    pub has_alpha: bool,
    /// Defaults to transparent black with alpha, else opaque white.
    pub background: Option<[u8; 4]>,
    /// `[scaleX, scaleY, translateX, translateY]`.
    pub transform: [f64; 4],
    pub paths: &'a [RasterPath],
}

/// Owned premultiplied BGRA pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RasterImage { pub width: i64, pub height: i64, pub bgra: Vec<u8>, pub has_alpha: bool }

// Packed channel multiplication uses this integer approximation to /255.
// Exact rounding differs at products such as 239*247 and changes native bytes.
fn divide255(value: u32) -> u32 { (value + (value >> 8) + 128) >> 8 }
fn divide255_simd(value: u32) -> u32 { let biased = value + 128; (biased + (biased >> 8)) >> 8 }

fn premultiply(color: [u8; 4]) -> [u32; 4] {
    let mut result = color.map(u32::from);
    if color[3] != 255 {
        for channel in &mut result[..3] {
            *channel = divide255(*channel * color[3] as u32);
        }
    }
    result
}

fn mapped_commands(path: &RasterPath, transform: &[f64; 4]) -> Result<Vec<PathCommand>, RasterError> {
    let commands = &path.commands;
    if path.stroke && (commands.len() != 2 || !matches!(commands[0], PathCommand::M(_))
        || !matches!(commands[1], PathCommand::L(_) | PathCommand::C(_))) {
        return fail("A cosmetic stroke needs one M followed by one L or C edge.");
    }
    let map = |values: &mut [f64]| -> Result<(), RasterError> {
        for (index, value) in values.iter_mut().enumerate() {
            if !value.is_finite() { return fail("Raster coordinates must be finite numbers."); }
            let mapped = *value * transform[index % 2] + transform[2 + index % 2];
            if !mapped.is_finite() || mapped.abs() > 32767.0 {
                return fail("Raster coordinates exceed the current scan converter range.");
            }
            *value = mapped;
        }
        Ok(())
    };
    commands.iter().map(|&command| {
        let mut command = command;
        match &mut command {
            PathCommand::M(values) | PathCommand::L(values) => map(values)?,
            PathCommand::C(values) => map(values)?,
            PathCommand::Z => {}
        }
        Ok(command)
    }).collect()
}

fn path_outline(commands: &[PathCommand]) -> Result<Outline, RasterError> {
    let mut outline = Outline::default();
    let mut start: Option<usize> = None;
    let close = |outline: &mut Outline, start: &mut Option<usize>| {
        let Some(first) = start.take() else { return };
        let first_point = outline.points[first];
        if *outline.points.last().unwrap() != first_point {
            outline.points.push(first_point);
            outline.tags.push(1);
        }
        outline.contours.push(outline.tags.len() as i32 - 1);
    };
    let point = |outline: &mut Outline, [x, y]: [f64; 2], tag: u8| {
        outline.points.push([(x * 64.0).trunc() as i32, (y * 64.0).trunc() as i32]);
        outline.tags.push(tag);
    };
    for command in commands {
        if let PathCommand::M(values) = *command {
            close(&mut outline, &mut start);
            start = Some(outline.tags.len());
            point(&mut outline, values, 1);
            continue;
        }
        if start.is_none() { return fail("Start each raster subpath with M."); }
        match *command {
            PathCommand::L(values) => point(&mut outline, values, 1),
            PathCommand::C(v) => {
                point(&mut outline, [v[0], v[1]], 2);
                point(&mut outline, [v[2], v[3]], 2);
                point(&mut outline, [v[4], v[5]], 1);
            }
            _ => close(&mut outline, &mut start),
        }
    }
    close(&mut outline, &mut start);
    Ok(outline)
}

/// Each coverage attempt: QPainter has already composed successful bands when
/// it grows the pool, so every attempt, including partial ones, is composited.
fn path_coverage(
    width: i64,
    height: i64,
    outline: &Outline,
    even_odd: bool,
    pool_size: &mut i32,
    mut composite: impl FnMut(usize, u32),
) -> Result<(), RasterError> {
    let mut draw = |spans: &[Span]| {
        for s in spans {
            let start = s.y as usize * width as usize + s.x as usize;
            for pixel in start..start + s.len as usize {
                composite(pixel, u32::from(s.coverage));
            }
        }
    };
    let bounds = [width as i32, height as i32];
    let window = Window { bounds, clip: [0, 0, bounds[0], bounds[1]] };
    let complete = coverage_spans(window, outline, even_odd, pool_size, &mut draw)?;
    draw(&complete);
    Ok(())
}

fn coverage_spans(
    window: Window,
    outline: &Outline,
    even_odd: bool,
    pool_size: &mut i32,
    mut partial: impl FnMut(&[Span]),
) -> Result<Vec<Span>, RasterError> {
    let mut spans = Vec::new();
    loop {
        spans.clear();
        let status = gray_raster::coverage(window, outline, even_odd, &mut spans, *pool_size);
        if status != 0 && status != ROTTEN_GLYPH {
            return fail(format!("Raster coverage failed with status {status}."));
        }
        if status == 0 {
            return Ok(spans);
        }
        partial(&spans);
        *pool_size *= 2;
        if *pool_size > 1024 * 1024 {
            return fail("Raster coverage exceeds the one MiB pool limit.");
        }
    }
}

/// Internal paint source for a rasterized path.
enum PathPaint<'a> {
    Solid([u8; 4]),
    Region(&'a RegionPaint, u8),
    Seam {
        left: Option<&'a RegionPaint>,
        left_color: [u8; 4],
        right: Option<&'a RegionPaint>,
        right_color: [u8; 4],
    },
}

fn rgb_to_bgra(rgb: [f64; 3], alpha: u8) -> [u8; 4] {
    [
        rgb[2].clamp(0.0, 255.0).round() as u8,
        rgb[1].clamp(0.0, 255.0).round() as u8,
        rgb[0].clamp(0.0, 255.0).round() as u8,
        alpha,
    ]
}

fn sample_path_paint(paint: &PathPaint<'_>, sx: f64, sy: f64) -> [u8; 4] {
    match *paint {
        PathPaint::Solid(color) => color,
        PathPaint::Region(region_paint, alpha) => rgb_to_bgra(region_paint.rgb_at([sx, sy]), alpha),
        PathPaint::Seam { left, left_color, right, right_color } => {
            let a = left.map_or(left_color, |p| rgb_to_bgra(p.rgb_at([sx, sy]), left_color[3]));
            let b = right.map_or(right_color, |p| rgb_to_bgra(p.rgb_at([sx, sy]), right_color[3]));
            std::array::from_fn(|i| ((a[i] as u32 + b[i] as u32) / 2) as u8)
        }
    }
}

/// Render fills and one-pixel square-capped edges to owned premultiplied BGRA.
/// Fitted scene assembly remains a separate operation.
pub fn rasterize_paths(input: &RasterInput) -> Result<RasterImage, RasterError> {
    let paints: Vec<PathPaint<'_>> = input.paths.iter().map(|path| PathPaint::Solid(path.color)).collect();
    rasterize_painted_paths(input, &paints)
}

fn rasterize_painted_paths(input: &RasterInput, paints: &[PathPaint<'_>]) -> Result<RasterImage, RasterError> {
    let &RasterInput { width, height, has_alpha, background, transform, paths } = input;
    let pixels = image_size(width, height).map_err(|error| RasterError(error.0))?;
    if width > 32767 || height > 32767 { return fail("Raster dimensions exceed the current scan converter range."); }
    if transform.iter().any(|value| !value.is_finite()) {
        return fail("Raster transform needs four finite scale/translation values.");
    }
    let initial = background.unwrap_or(if has_alpha { [0, 0, 0, 0] } else { [255, 255, 255, 255] });
    if !has_alpha && initial[3] != 255 { return fail("Opaque raster output needs an opaque background."); }
    let fill = premultiply(initial).map(|value| value as u8);
    let mut bgra = fill.repeat(pixels);
    // The reference RGB32 blend remains scalar. Its premultiplied ARGB32 blend
    // uses MMX/SSE, which biases before the high-byte correction instead.
    let multiply: fn(u32) -> u32 = if has_alpha { divide255_simd } else { divide255 };
    let mut pool_size = 8192;
    let width_usize = width as usize;
    for (path, paint) in paths.iter().zip(paints.iter()) {
        let commands = mapped_commands(path, &transform)?;
        let outline = if path.stroke {
            let PathCommand::M(start) = commands[0] else { unreachable!() };
            path_outline(&square_stroke::square_stroke(start, &commands[1]))?
        } else {
            path_outline(&commands)?
        };
        let even_odd = !path.stroke && path.fill_rule == FillRule::EvenOdd;
        let solid = match *paint {
            PathPaint::Solid(c) => Some(premultiply(c)),
            _ => None,
        };
        path_coverage(width, height, &outline, even_odd, &mut pool_size, |pixel, amount| {
            let color = solid.unwrap_or_else(|| {
                let px = (pixel % width_usize) as f64 + 0.5;
                let py = (pixel / width_usize) as f64 + 0.5;
                let sx = (px - transform[2]) / transform[0];
                let sy = (py - transform[3]) / transform[1];
                premultiply(sample_path_paint(paint, sx, sy))
            });
            let alpha = multiply(color[3] * amount);
            let inverse = 255 - alpha;
            let target = &mut bgra[pixel * 4..pixel * 4 + 4];
            for channel in 0..3 {
                target[channel] = (multiply(color[channel] * amount) + multiply(target[channel] as u32 * inverse)) as u8;
            }
            target[3] = (alpha + multiply(target[3] as u32 * inverse)) as u8;
        })?;
    }
    Ok(RasterImage { width, height, bgra, has_alpha })
}

/// Collects cutout fills in exporter order as raster paths.
struct FillCollector<'a> {
    paints: Option<&'a RegionPaints>,
    fills: Vec<(RasterPath, PathPaint<'a>)>,
}

impl<'a> VectorWriter for FillCollector<'a> {
    type Error = std::convert::Infallible;
    fn accept_color(&mut self, _bgra: &[u8; 4]) -> bool { true }
    fn begin_shape(&mut self, bgra: &[u8; 4], _has_holes: bool) -> Result<(), Self::Error> {
        self.fills.push((
            RasterPath { color: *bgra, fill_rule: FillRule::EvenOdd, stroke: false, commands: Vec::new() },
            PathPaint::Solid(*bgra),
        ));
        Ok(())
    }
    fn begin_region(&mut self, region: usize, bgra: &[u8; 4], _has_holes: bool) -> Result<(), Self::Error> {
        let paint = self.paints
            .and_then(|table| table.get(&region))
            .map_or(PathPaint::Solid(*bgra), |region_paint| PathPaint::Region(region_paint, bgra[3]));
        self.fills.push((
            RasterPath { color: *bgra, fill_rule: FillRule::EvenOdd, stroke: false, commands: Vec::new() },
            paint,
        ));
        Ok(())
    }
    fn end_shape(&mut self, _bgra: &[u8; 4], _has_holes: bool) -> Result<(), Self::Error> { Ok(()) }
    fn line(&mut self, start: &FitNode, end: &FitNode, start_kind: u8) -> Result<(), Self::Error> {
        let commands = &mut self.fills.last_mut().unwrap().0.commands;
        if start_kind != 0 { commands.push(PathCommand::M([start.x, start.y])); }
        commands.push(PathCommand::L([end.x, end.y]));
        Ok(())
    }
    fn cubic(&mut self, points: &[f64; 8], start_kind: u8, _backwards: bool) -> Result<(), Self::Error> {
        let commands = &mut self.fills.last_mut().unwrap().0.commands;
        if start_kind != 0 { commands.push(PathCommand::M([points[0], points[1]])); }
        commands.push(PathCommand::C(points[2..].try_into().unwrap()));
        Ok(())
    }
}

/// `renderBitmap` input: completed fitted geometry at source size.
#[derive(Debug, Clone, Copy)]
pub struct BitmapScene<'a> {
    pub geometry: &'a FittedGeometry,
    pub width: i64,
    pub height: i64,
    pub scale: f64,
    pub has_alpha: bool,
    pub hidden_regions: &'a [i64],
}

/// Render completed fitted geometry to the native premultiplied image storage.
/// File-specific channel conversion belongs to bitmap-export.
pub fn render_bitmap(scene: &BitmapScene) -> Result<RasterImage, RasterError> {
    render_bitmap_painted(scene, None)
}

/// Render completed fitted geometry with optional fitted gradient paints.
pub fn render_bitmap_painted(scene: &BitmapScene, paints: Option<&RegionPaints>) -> Result<RasterImage, RasterError> {
    let &BitmapScene { geometry, width, height, scale, has_alpha, hidden_regions } = scene;
    if !scale.is_finite() || scale <= 0.0 { return fail("Bitmap scale must be a positive finite number."); }
    let mut options = read_vector_output(&VectorOutputInput { layout: Layout::Stacked, hidden_regions,
        ..VectorOutputInput::new(geometry, width, height) }, "Bitmap").map_err(|error| RasterError(error.0))?;
    if let Some(shades) = crate::paint_layers::surface(geometry, &options) {
        let mut raster = shades.render(
            (width as f64 * scale).round() as i64,
            (height as f64 * scale).round() as i64,
            scale,
            [0.; 2],
        )?;
        if raster.has_alpha && !has_alpha {
            // Opaque bitmap destinations start on white paper.
            for pixel in raster.bgra.as_chunks_mut::<4>().0 {
                let white = 255 - pixel[3];
                for c in &mut pixel[..3] {
                    *c += white;
                }
                pixel[3] = 255;
            }
        }
        raster.has_alpha = has_alpha;
        return Ok(raster);
    }
    options.shape_mode = 1;
    let mut collector = FillCollector { paints, fills: Vec::new() };
    let Ok(()) = walk_vector_output(geometry, &options, &mut collector);
    // The native scene preallocates cubic slots, then appends every line in
    // region traversal order. Shared cubic slots retain the last write.
    let mut seams: Vec<Option<(RasterPath, PathPaint<'_>)>> = Vec::new();
    if !has_alpha {
        let curves: HashMap<usize, &[f64; 8]> = geometry.cubics.iter().map(|curve| (curve.index, &curve.points)).collect();
        seams.resize_with(geometry.cubic_storage_slots, || None);
        for (region_index, region) in geometry.regions.iter().enumerate() {
            let left_paint = paints.and_then(|table| table.get(&region_index));
            for edge in &region.edges {
                let (neighbor, right_paint) = if edge[2] < 0 {
                    ([region.bgra[0], region.bgra[1], region.bgra[2], 0], None)
                } else {
                    let neighbor_index = edge[2] as usize;
                    (geometry.regions[neighbor_index].bgra, paints.and_then(|table| table.get(&neighbor_index)))
                };
                let color = std::array::from_fn(|i| ((region.bgra[i] as u32 + neighbor[i] as u32) / 2) as u8);
                let paint = if left_paint.is_some() || right_paint.is_some() {
                    PathPaint::Seam { left: left_paint, left_color: region.bgra, right: right_paint, right_color: neighbor }
                } else {
                    PathPaint::Solid(color)
                };
                let commands = if edge[1] == 0 {
                    let (start, end) = (&geometry.nodes[edge[3] as usize], &geometry.nodes[edge[4] as usize]);
                    vec![PathCommand::M([start.x, start.y]), PathCommand::L([end.x, end.y])]
                } else {
                    let points = curves[&(edge[0] as usize)];
                    let oriented = if edge[1] == 2 { reverse_cubic_points(points) } else { *points };
                    vec![PathCommand::M([oriented[0], oriented[1]]), PathCommand::C(oriented[2..].try_into().unwrap())]
                };
                let path = RasterPath { color, fill_rule: FillRule::EvenOdd, stroke: true, commands };
                if edge[1] == 0 { seams.push(Some((path, paint))); } else { seams[edge[0] as usize] = Some((path, paint)); }
            }
        }
    }
    let (paths, path_paints): (Vec<RasterPath>, Vec<PathPaint<'_>>) = seams.into_iter().flatten()
        .filter(|(path, _)| path.color[3] >= 250)
        .chain(collector.fills)
        .unzip();
    rasterize_painted_paths(&RasterInput {
        width: (width as f64 * scale + 0.5).floor() as i64,
        height: (height as f64 * scale + 0.5).floor() as i64,
        has_alpha, background: None, transform: [scale, scale, 0.0, 0.0], paths: &paths,
    }, &path_paints)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contour_fitting::FitRegion;
    use crate::region_gradient::{GradientGeometry, RegionPaint, RegionPaints};

    #[test]
    fn render_bitmap_painted_samples_region_gradient() {
        let node = |x, y| FitNode { x, y, kind: 0, cubic: -1 };
        let geometry = FittedGeometry {
            layers: None,
            nodes: vec![node(0.0, 0.0), node(4.0, 0.0), node(4.0, 2.0), node(0.0, 2.0)],
            cubics: Vec::new(),
            cubic_storage_slots: 0,
            regions: vec![FitRegion {
                bgra: [128, 128, 128, 255],
                pixel_count: 8,
                color_index: 0,
                parent: -1,
                contour: vec![0, 1, 2, 3],
                boundary: Vec::new(),
                edges: vec![
                    [0, 0, -1, 0, 1, 0, 1],
                    [1, 0, -1, 1, 2, 1, 2],
                    [2, 0, -1, 2, 3, 2, 3],
                    [3, 0, -1, 3, 0, 3, 0],
                ],
            }],
        };
        let mut paints = RegionPaints::new();
        paints.insert(0, RegionPaint {
            geometry: GradientGeometry::Linear { ends: [[0.0, 0.0], [4.0, 0.0]] },
            colors: [[0, 0, 0], [255, 0, 0]],
            middle: vec![],
        });
        let scene = BitmapScene {
            geometry: &geometry,
            width: 4,
            height: 2,
            scale: 1.0,
            has_alpha: false,
            hidden_regions: &[],
        };
        let flat = render_bitmap(&scene).unwrap();
        let painted = render_bitmap_painted(&scene, Some(&paints)).unwrap();
        assert_eq!(flat.bgra[2], 128);
        assert_eq!(flat.bgra[3 * 4 + 2], 128);
        assert!(painted.bgra[2] < 64, "left pixel should be dark red, got {}", painted.bgra[2]);
        assert!(painted.bgra[3 * 4 + 2] > 192, "right pixel should be bright red, got {}", painted.bgra[3 * 4 + 2]);
        assert_eq!(render_bitmap_painted(&scene, None).unwrap(), flat);
    }
}
