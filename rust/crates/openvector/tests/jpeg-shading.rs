//! Automatic tracing of a soft-shaded drawing saved as a low-quality JPEG.
//!
//! The ellipse darkens to the right and downward. Compression breaks this
//! smooth gradient into 8x8 tiles. Compare the trace with the original formula
//! to check the shading, the outline and a faint line through the middle.
use openvector::bitmap_codecs::encode_jpeg;
use openvector::bitmap_raster::{BitmapScene, render_bitmap_painted};
use openvector::image_document::ImageDocument;
use openvector::image_input::{decode_image, resolve_image_filename};
use openvector::palette::CoreSession;
use serde_json::json;

const WIDTH: usize = 240;
const HEIGHT: usize = 176;
const BLOCK: usize = 8;
const RX: f64 = 92.;
const RY: f64 = 72.;
type Rgb = [f64; 3];

/// 0 at the center of the shaded body, 1 on its outline.
fn body(x: f64, y: f64) -> f64 { ((x - 118.5) / RX).hypot((y - 87.3) / RY) }

/// Distance to the center of the faint line, an arc across the body.
fn line(x: f64, y: f64) -> f64 { ((x - 60.).hypot(y - 190.) - 120.).abs() }

fn illumination(x: f64, y: f64) -> f64 {
    let t = ((0.8 * (x - 118.5) + 0.6 * (y - 87.3)) / 170. + 0.5).clamp(0., 1.);
    1. - 0.6 * t * t * (3. - 2. * t)
}

fn paint(x: f64, y: f64, with_line: bool) -> Rgb {
    if body(x, y) >= 1. { return [238., 230., 214.]; }
    let mut light = illumination(x, y);
    if with_line && line(x, y) < 1.5 && body(x, y) < 0.8 { light -= 0.07; }
    [226. * light, 142. * light, 96. * light]
}

fn centers() -> impl Iterator<Item = (f64, f64)> {
    (0..WIDTH * HEIGHT).map(|i| ((i % WIDTH) as f64 + 0.5, (i / WIDTH) as f64 + 0.5))
}

/// Average 4x4 samples in each pixel, as a drawing program does.
fn sample_drawing(paint: impl Fn(f64, f64) -> Rgb) -> Vec<Rgb> {
    centers().map(|(x, y)| {
        let mut sum = [0.; 3];
        for k in 0..16 {
            let sample = paint(x + (k % 4) as f64 / 4. - 0.375, y + (k / 4) as f64 / 4. - 0.375);
            for c in 0..3 { sum[c] += sample[c] / 16.; }
        }
        sum
    }).collect()
}

fn drawing(with_line: bool) -> Vec<Rgb> {
    sample_drawing(|x, y| paint(x, y, with_line))
}

/// The bundled encoder fixes the quality at 75. Reduce contrast about the JPEG
/// midpoint and scale the quantizers back up to simulate roughly quality 25.
fn coarse_jpeg(pixels: &[Rgb]) -> Vec<u8> {
    let bgra: Vec<u8> = pixels.iter().flat_map(|&[r, g, b]| {
        let soft = |v: f64| (128. + (v - 128.) / 4.).round() as u8;
        [soft(b), soft(g), soft(r), 255]
    }).collect();
    let mut jpeg = encode_jpeg(WIDTH as i64, HEIGHT as i64, &bgra).unwrap();
    let (mut at, mut tables) = (2, 0);
    while jpeg[at + 1] != 0xda {
        let end = at + 2 + usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]));
        if jpeg[at + 1] == 0xdb {
            // One table identifier, then 64 steps.
            for table in jpeg[at + 4..end].chunks_exact_mut(65) {
                for step in &mut table[1..] { *step = step.checked_mul(4).unwrap(); }
                tables += 1;
            }
        }
        at = end;
    }
    assert_eq!(tables, 2, "one brightness table and one color table");
    jpeg
}

fn rgb(bgra: &[u8]) -> Vec<Rgb> {
    bgra.chunks_exact(4).map(|p| [p[2].into(), p[1].into(), p[0].into()]).collect()
}

fn automatic(jpeg: &[u8]) -> ImageDocument {
    let mut document = CoreSession::default().create_document();
    let file = resolve_image_filename("shading.jpg");
    document.set_decoded_source(&decode_image(jpeg).unwrap(), file.shadow_control.into()).unwrap();
    document.run_automatic(&json!({"extension": file.extension})).unwrap();
    document
}

fn render_4x(document: &ImageDocument) -> Vec<Rgb> {
    let geometry = document.presentation_geometry().unwrap();
    let rendered = render_bitmap_painted(&BitmapScene {
        geometry: &geometry, width: WIDTH as i64, height: HEIGHT as i64,
        scale: 4., has_alpha: false, hidden_regions: &[],
    }, Some(&document.state().fitting.as_ref().unwrap().paints)).unwrap();
    rgb(&rendered.bgra)
}

fn pixel_colors(fine: &[Rgb]) -> Vec<Rgb> {
    // The renderer can leave a hairline where two shapes meet. Take the median of
    // the 16 samples in each pixel, so that only the painted colors count.
    (0..WIDTH * HEIGHT).map(|i| std::array::from_fn(|c| {
        let corner = (i / WIDTH * WIDTH * 4 + i % WIDTH) * 4;
        let mut samples: [f64; 16] = std::array::from_fn(|k| fine[corner + k / 4 * WIDTH * 4 + k % 4][c]);
        samples.sort_by(f64::total_cmp);
        (samples[7] + samples[8]) / 2.
    })).collect()
}

#[derive(Debug)]
struct Shading {
    /// Share of all color change that falls between two codec blocks. An even slope has 1/8.
    on_block_edges: f64,
    /// Change toward the light, as a share of the true change. The drawing has none.
    wrong_way: f64,
    /// Root mean square distance from the drawing, in levels.
    error: f64,
}

/// Measure only where the drawing is smooth: more than a block's diagonal from
/// the outline and the line, so no brightness block there contains an edge.
fn shading(image: &[Rgb], truth: &[Rgb]) -> Shading {
    let smooth: Vec<bool> = centers().map(|(x, y)| (1. - body(x, y)) * RY > 12. && line(x, y) > 12.).collect();
    let (mut change, mut on_edges, mut wrong, mut true_change) = (0., 0., 0., 0.);
    let (mut squares, mut count) = (0., 0.);
    for i in (0..WIDTH * HEIGHT).filter(|&i| smooth[i]) {
        for c in 0..3 {
            squares += (image[i][c] - truth[i][c]).powi(2);
            count += 1.;
            for (next, position) in [(i + 1, i % WIDTH), (i + WIDTH, i / WIDTH)] {
                if !smooth[next] { continue; }
                let step = image[next][c] - image[i][c];
                change += step.abs();
                wrong += step.max(0.);
                true_change += (truth[next][c] - truth[i][c]).abs();
                if position % BLOCK == BLOCK - 1 { on_edges += step.abs(); }
            }
        }
    }
    Shading { on_block_edges: on_edges / change, wrong_way: wrong / true_change, error: f64::sqrt(squares / count) }
}

/// How much darker the line is than the body on both sides of it, in levels.
/// `plain` is the drawing without the line; subtracting it removes the shading.
fn line_contrast(image: &[Rgb], plain: &[Rgb]) -> f64 {
    let mean = |from: f64, to: f64| {
        let (mut sum, mut count) = (0., 0.);
        for (i, (x, y)) in centers().enumerate() {
            if body(x, y) < 0.7 && (from..to).contains(&line(x, y)) {
                sum += (0..3).map(|c| (image[i][c] - plain[i][c]) / 3.).sum::<f64>();
                count += 1.;
            }
        }
        sum / count
    };
    mean(4., 7.) - mean(0., 1.)
}

#[test]
fn low_quality_jpeg_shading_traces_as_a_smooth_slope() {
    let (truth, plain) = (drawing(true), drawing(false));
    let jpeg = coarse_jpeg(&truth);
    let decoded = rgb(&decode_image(&jpeg).unwrap().bgra);
    let fine = render_4x(&automatic(&jpeg));
    let traced = pixel_colors(&fine);

    let (source, result) = (shading(&decoded, &truth), shading(&traced, &truth));
    let [drawn, kept, left] = [&truth, &decoded, &traced].map(|image| line_contrast(image, &plain));

    // Compare each rendered sample with the ellipse at that same point.
    // Half coverage lies midway between the local paint and the paper.
    let misses = fine.iter().enumerate().filter(|&(i, rgb)| {
        let x = ((i % (4 * WIDTH)) as f64 + 0.5) / 4.;
        let y = ((i / (4 * WIDTH)) as f64 + 0.5) / 4.;
        (rgb[1] < (142. * illumination(x, y) + 230.) / 2.) != (body(x, y) < 1.)
    }).count();
    // Area of disagreement per unit of outline, using a lower bound for
    // the ellipse perimeter. Half a rendered sample is 1/8 of a source pixel.
    let outline_error = misses as f64 / 16. / (std::f64::consts::PI * (RX + RY));
    let report = format!("\n  JPEG  {source:?}\n  trace {result:?}\n  line contrast: drawn {drawn:.2}, JPEG {kept:.2}, trace {left:.2}\n  outline error {outline_error:.3} px");

    // The input must show the damage and still hold the line, or the test proves nothing.
    assert!(source.on_block_edges > 0.5 && kept > 0.75 * drawn, "unsuitable JPEG{report}");

    // Check the detail and the true colors too. A blurred line or a flat body is also smooth.
    let failures: Vec<&str> = [
        (outline_error > 0.125, "the silhouette deviates by more than half a rendered sample on average"),
        (result.on_block_edges > 0.25, "codec tiles: block edges hold over twice their even share of the shading"),
        (result.wrong_way > 0.1, "noise or specks: over a tenth of the shading runs toward the light"),
        (result.error > source.error, "wrong shading: the trace is further from the drawing than the JPEG is"),
        (left < 0.75 * drawn, "lost detail: the faint line lost over a quarter of its contrast"),
    ].into_iter().filter_map(|(failed, message)| failed.then_some(message)).collect();
    assert!(failures.is_empty(), "{}{report}", failures.join("\n"));
}

#[test]
fn switching_from_automatic_to_a_fixed_palette_uses_the_original_pixels() {
    let file = resolve_image_filename("shading.jpg");
    let decoded = decode_image(&coarse_jpeg(&drawing(true))).unwrap();
    let mut document = CoreSession::default().create_document();
    document.set_decoded_source(&decoded, file.shadow_control.into()).unwrap();
    let traced = document.run_automatic(&json!({"extension": file.extension})).unwrap();
    assert!(traced.state.original.bgra == decoded.bgra);
    assert!(traced.state.source.bgra != decoded.bgra);

    let mut settings = traced.settings;
    settings.palette_mode = 1;
    settings.palette = vec![0.2, 0.3, 0.5, 1., 0.8, 0.9, 1., 1.];
    let controls = serde_json::Value::Object(settings.to_json());
    let switched = document.segment(&controls, None).unwrap();

    // A fresh document given only pixels has no JPEG evidence to influence its choices.
    let mut fresh = CoreSession::default().create_document();
    fresh.set_source(WIDTH, HEIGHT, &decoded.bgra, false, file.shadow_control.into()).unwrap();
    let manual = fresh.segment(&controls, None).unwrap();
    assert!(switched.source.bgra == manual.source.bgra);
    assert!(switched.segmentation == manual.segmentation);
}

#[test]
fn a_small_printed_pattern_survives_on_shaded_paper() {
    // Fourteen checks per side, so the print ends partway through a JPEG block.
    let ink = |x: usize, y: usize| (x / 2 + y / 2) % 2 == 1;
    let print = 48..76;
    let drawing: Vec<_> = (0..WIDTH * HEIGHT).map(|i| {
        let (x, y) = (i % WIDTH, i / WIDTH);
        let shade = x as f64 / 4. + y as f64 / 10.;
        if print.contains(&x) && print.contains(&y) && ink(x, y) {
            [64.; 3]
        } else {
            [226. - shade, 242. - shade, 224. - shade]
        }
    }).collect();
    let jpeg = coarse_jpeg(&drawing);
    let decoded = rgb(&decode_image(&jpeg).unwrap().bgra);
    let traced = pixel_colors(&render_4x(&automatic(&jpeg)));

    // Every complete block has equal areas of ink and paper. A good average
    // over the print can hide a whole block that merged into a flat color.
    let blocks = (print.start..=print.end - BLOCK).step_by(BLOCK);
    for y in blocks.clone() {
        for x in blocks.clone() {
            let contrast = |pixels: &[Rgb]| (0..BLOCK * BLOCK).map(|i| {
                let (u, v) = (x + i % BLOCK, y + i / BLOCK);
                let green = pixels[v * WIDTH + u][1];
                if ink(u, v) { -green } else { green }
            }).sum::<f64>() * 2. / (BLOCK * BLOCK) as f64;
            let [drawn, before, after] = [&drawing, &decoded, &traced].map(|p| contrast(p));
            assert!(before > 0.75 * drawn && after > 0.75 * drawn, "contrast at {x},{y}: drawn {drawn}, JPEG {before}, trace {after}");
        }
    }
}

#[test]
fn diagonal_print_keeps_its_contrast_on_shaded_paper() {
    // Cover a disc with two-pixel checks turned by 45 degrees. The print
    // has no outline to separate it from the surrounding gradient.
    let radius = |x: f64, y: f64| (x - 96.).hypot(y - 80.);
    let cell = |p: f64| (p / (2. * std::f64::consts::SQRT_2)).floor() as i32;
    let drawing: Vec<_> = centers().map(|(x, y)| {
        let shade = x / 5. + y / 8.;
        let paper = [240. - shade, 248. - shade, 224. - shade];
        if radius(x, y) >= 36. { return paper; }
        let ink = (0..16).filter(|k| {
            let u = x + (k % 4) as f64 / 4. - 0.375;
            let v = y + (k / 4) as f64 / 4. - 0.375;
            (cell(u + v) + cell(u - v)) & 1 == 1
        }).count() as f64 / 16.;
        paper.map(|level| level + ink * (44. - level))
    }).collect();
    let jpeg = coarse_jpeg(&drawing);
    let decoded = rgb(&decode_image(&jpeg).unwrap().bgra);
    let traced = pixel_colors(&render_4x(&automatic(&jpeg)));

    // Measure the same light and dark pixels in all three images. A gray
    // patch can have the right mean while losing the whole pattern.
    let contrast = |image: &[Rgb]| {
        let (mut light, mut dark) = ((0., 0.), (0., 0.));
        for (i, (x, y)) in centers().enumerate() {
            if radius(x, y) >= 24. { continue; }
            let tone = if drawing[i][1] > 180. { &mut light }
                else if drawing[i][1] < 80. { &mut dark }
                else { continue };
            tone.0 += image[i][1];
            tone.1 += 1.;
        }
        light.0 / light.1 - dark.0 / dark.1
    };
    let [drawn, before, after] = [&drawing, &decoded, &traced].map(|p| contrast(p));
    assert!(before > 0.75 * drawn && after > 0.75 * drawn, "contrast drawn {drawn}, JPEG {before}, trace {after}");
}

#[test]
fn smoothing_does_not_drag_ink_across_small_checks() {
    // At a shallow angle the opposing sides of a check look like one
    // continuous diagonal. A long curve through them cuts across the paper.
    let bgra: Vec<u8> = centers().flat_map(|(x, y)| {
        let u = ((3. * x + y) / 6.).floor() as i32;
        let v = ((3. * y - x) / 6.).floor() as i32;
        if (x - 99.).abs() <= 35. && (y - 81.).abs() <= 30. && (u + v) & 1 == 1 {
            return [52, 45, 28, 255];
        }
        let tone = (0.32 * x + y * 0.13).round() as u8;
        [218 - tone, 245 - tone, 241 - tone, 255]
    }).collect();
    let jpeg = encode_jpeg(WIDTH as i64, HEIGHT as i64, &bgra).unwrap();
    let fine = render_4x(&automatic(&jpeg));
    // Check coverage within each pixel. Averaging over the pattern would
    // hide dark slashes that exchange the positions of ink and paper.
    for (i, (x, y)) in centers().enumerate() {
        if (x - 99.).abs() > 31. || (y - 81.).abs() > 26. { continue; }
        let start = (i / WIDTH * WIDTH * 4 + i % WIDTH) * 4;
        let green = (0..16).map(|k| fine[start + k / 4 * WIDTH * 4 + k % 4][1]).sum::<f64>() / 16.;
        let expected = f64::from(bgra[4 * i + 1]);
        assert!((green - expected).abs() < 64., "at {x},{y} green changed from {expected} to {green}");
    }
}

/// A tilted badge with a narrow border, two different kinds of white mark
/// and a soft shadow. None of the three outlines follows the JPEG block grid.
fn badge(x: f64, y: f64) -> Rgb {
    let (u, v) = (x - 118.4, y - 74.2);
    let (a, b) = (0.96 * u - 0.28 * v, 0.28 * u + 0.96 * v);
    let outside = |inset: f64| (a / (94. - inset)).hypot(b / (62. - inset)) > 1.;
    if outside(0.) {
        let r = ((x - 123.) / 77.).hypot((y - 141.) / 15.);
        return [243., 247., 242.].map(|c| c - 84. * (-r * r).exp());
    }
    if outside(5.) { return [23., 58., 82.]; }
    if outside(10.) { return [135., 216., 230.]; }
    if (u + 35.).abs() < 12. && v.abs() < 13.
        || (u - 20.).abs() < 31. && (v - 11. * (u / 11.).sin()).abs() < 7.
    {
        return [251., 251., 246.];
    }
    let light = (y + 0.3 * x) / 200.;
    [32., 152. - light * 67., 173. - light * 92.]
}

#[test]
fn continuous_borders_and_straight_sides_survive_jpeg() {
    let truth = sample_drawing(badge);
    let jpeg = coarse_jpeg(&truth);
    let fine = render_4x(&automatic(&jpeg));
    let green = |x: f64, y: f64| fine[(y * 4.) as usize * WIDTH * 4 + (x * 4.) as usize][1];
    // Walk normal to each edge in the render. Crossings must stay near
    // the intended curve even at the worst point, including over the shadow.
    let mut worst = [0_f64; 3];
    for i in 0..1024 {
        let (s, c) = (std::f64::consts::TAU * i as f64 / 1024.).sin_cos();
        for (j, inset) in [0., 5., 10.].into_iter().enumerate() {
            let from = |d: f64| {
                let (a, b) = ((94. - inset + d) * c, (62. - inset + d) * s);
                green(118.4 + 0.96 * a + 0.28 * b, 74.2 - 0.28 * a + 0.96 * b)
            };
            let crossing = (0..=32).map(|k| 2. - k as f64 / 8.)
                .find(|&d| match j { 0 => from(d) < 110., 1 => from(d) > 140., _ => from(d) < 165. })
                .unwrap_or(-2.);
            worst[j] = worst[j].max(crossing.abs());
        }
    }
    // The white rectangle is separate from the curved stripe. Check both
    // straight sides and the corners, not just how much white ink is left.
    let mut sides = 0_f64;
    for x in 72..95 {
        for (y, sign) in [(61.2, 1.), (87.2, -1.)] {
            let error = (-8..=8).map(|k| k as f64 / 4.).find(|&d| green(x as f64 + 0.5, y + sign * d) > 185.);
            sides = sides.max(error.unwrap_or(2.).abs());
        }
    }
    assert!(worst.iter().all(|&d| d <= 0.5) && sides <= 0.5, "worst departures in source pixels: {worst:?}, rectangle {sides}");
}

/// A rounded tile lit from above: a dark rim, a trim three pixels wide and only 12 levels
/// brighter than the face, and the face. The light falls by several times that step.
#[test]
fn a_faint_trim_on_a_shaded_tile_keeps_its_edges() {
    let inside = |x: f64, y: f64, inset: f64| {
        let corner = 22. - inset;
        let [dx, dy] = [((x - 120.).abs() - (90. - inset - corner)).max(0.), ((y - 88.).abs() - (66. - inset - corner)).max(0.)];
        dx.hypot(dy) < corner
    };
    let tile = |x: f64, y: f64| -> Rgb {
        let light = 60. * (1. - y / HEIGHT as f64);
        if !inside(x, y, 0.) {
            let shadow = 80. / (1. + (0..60).filter(|&d| !inside(x, y - 6., -f64::from(d))).count() as f64 / 6.).powi(2);
            [240., 242., 238.].map(|v| v - shadow)
        }
        else if !inside(x, y, 4.) { [36., 80., 70.] }
        else { [48., 120., 98.].map(|v| v + light + if inside(x, y, 7.) { 0. } else { 12. }) }
    };
    let truth = sample_drawing(tile);
    let fine = render_4x(&automatic(&coarse_jpeg(&truth)));

    // Along the straight part of each side, find how much color the trace has too much or too
    // little within two pixels of an edge. Over the height of the step, that is its shift.
    let shift = |edge: f64, step: f64, across: &dyn Fn(f64, f64) -> (f64, f64)| {
        let mut sum = 0.;
        for along in 0..40 {
            for k in 0..12 {
                let (x, y) = across(edge + (k as f64 - 5.5) / 4., along as f64 * 2. + 0.125);
                sum += fine[(y * 4.) as usize * WIDTH * 4 + (x * 4.) as usize][1] - tile(x, y)[1];
            }
        }
        (sum / 40. / 4. / step).abs()
    };
    let left = |d: f64, along: f64| (30. + d, 50. + along);
    let bottom = |d: f64, along: f64| (80. + along, 154. - d);
    let shifts = [shift(7., 12., &left), shift(7., 12., &bottom)];
    assert!(shifts.iter().all(|&s| s < 0.35), "the trim's inner edge moved by {shifts:.2?} px on the left and bottom side");
}

const PAPER: Rgb = [244., 246., 236.];

#[test]
fn a_tilted_shadow_stays_smooth_behind_the_artwork() {
    // The disc hides the darkest part of the shadow.
    let page = |x: f64, y: f64| {
        let (u, v) = (x - 118., y - 142.);
        let r = ((0.94 * u + 0.34 * v) / 78.).powi(2) + ((0.94 * v - 0.34 * u) / 24.).powi(2);
        [0, 1, 2].map(|c| PAPER[c] + 0.5 * (-r).exp() * ([52., 40., 78.][c] - PAPER[c]))
    };
    let distance = |x: f64, y: f64| {
        let disc = (x - 112.).hypot(y - 88.) - 58.;
        let square = (x - 190.).abs().max((y - 40.).abs()) - 13.;
        disc.min(square)
    };
    let artwork = |x: f64, y: f64| {
        if distance(x, y) >= 0. { page(x, y) }
        else if (y - 88.).abs() < 9. && (x - 112.).abs() < 34. { [252., 250., 244.] }
        else if x > 170. { [190., 48., 52.] }
        else { [36., 92., 128.] }
    };
    let document = automatic(&coarse_jpeg(&sample_drawing(artwork)));
    let fine = render_4x(&document);
    let at = |i: usize| ((i % (4 * WIDTH)) as f64 / 4. + 0.125, (i / (4 * WIDTH)) as f64 / 4. + 0.125);
    let exposed = |i| { let (x, y) = at(i); distance(x, y) > 6. };
    let (mut squares, mut count) = (0., 0.);
    for i in (0..fine.len()).filter(|&i| exposed(i)) {
        let (x, y) = at(i);
        let truth = page(x, y);
        squares += (0..3).map(|c| (fine[i][c] - truth[c]).powi(2)).sum::<f64>() / 3.;
        count += 1.;
        // A quarter pixel changes the original by at most 1.2 levels.
        for next in [i + 1, i + 4 * WIDTH] {
            if next >= fine.len() || (next == i + 1 && next % (4 * WIDTH) == 0) || !exposed(next) { continue; }
            assert!((0..3).all(|c| (fine[next][c] - fine[i][c]).abs() <= 4.), "shadow seam at {x},{y}");
        }
    }
    let error = f64::sqrt(squares / count);
    assert!(error < 4., "shadow color error {error:.2}");
    for (x, y) in [(112, 88), (112, 60), (190, 40)] {
        let shown = fine[4 * y * 4 * WIDTH + 4 * x];
        let drawn = artwork(x as f64, y as f64);
        assert!((0..3).all(|c| (shown[c] - drawn[c]).abs() < 16.), "({x},{y}) shows {shown:?} for {drawn:?}");
    }
    assert!(document.export_svg(&Default::default()).unwrap().contains("gradientTransform="));
    let pdf = document.export_pdf(&Default::default()).unwrap();
    assert!(String::from_utf8_lossy(&pdf).contains("/ShadingType 3"));
}

#[test]
fn a_gradient_stays_smooth_when_only_a_crescent_is_visible() {
    // The brightest samples follow the blue shape. The true center of
    // the light is behind it, well away from that edge.
    let cover = |x: f64, y: f64| ((x - 97.) / 72.).hypot((y - 80.) / 46.);
    let truth = sample_drawing(|x, y| {
        if cover(x, y) < 1. { return [59., 67., 113.]; }
        if body(x, y) > 1. { return [239., 236., 228.]; }
        let u = (x - 121. + 0.19 * (y - 83.)) / 112.;
        let v = (y - 83.) / 91.;
        let t = u * u + v * v;
        [181. - 107. * t, 214. - 89. * t, 105. - 29. * t]
    });
    let painted = pixel_colors(&render_4x(&automatic(&coarse_jpeg(&truth))));
    let (mut squares, mut count, mut worst) = (0., 0., 0_f64);
    for (i, (x, y)) in centers().enumerate() {
        // Stay at least six pixels from real edges. Across a single
        // pixel here even the steepest part changes by under three levels.
        if body(x, y) > 0.92 || cover(x, y) < 1.15 { continue; }
        for c in 0..3 {
            squares += (truth[i][c] - painted[i][c]).powi(2);
            count += 1.;
            for next in [i + 1, i + WIDTH] {
                worst = worst.max((painted[i][c] - painted[next][c]).abs());
            }
        }
    }
    let error = f64::sqrt(squares / count);
    assert!(error < 3. && worst <= 5., "color error {error:.2}, largest step {worst}");
}

#[test]
fn drawn_bands_keep_their_separate_paints() {
    let banded = |x: f64, y: f64| {
        let r = ((x - 108.) / 92.).hypot((y - 100.) / 60.);
        let band = [1., 0.78, 0.56, 0.34].iter().filter(|&&edge| r < edge).count() as f64;
        if band == 0. { PAPER } else { [236. - 14. * band, 220. - 18. * band, 200. - 21. * band] }
    };
    let document = automatic(&coarse_jpeg(&sample_drawing(banded)));
    let labels = document.state().segmentation.as_ref().unwrap().indices.as_ref().unwrap();
    // One point in each band, from the middle outward, and one on the paper.
    let bands = [108, 148, 170, 190, 212].map(|x| labels[100 * WIDTH + x]);
    for (i, label) in bands.iter().enumerate() {
        assert!(!bands[..i].contains(label), "two bands became one region {bands:?}");
    }
}

fn panel_edges(x: f64, y: f64) -> [f64; 3] {
    let (a, b) = (x - 119.3, y - 87.8);
    let (u, v) = ((a * 0.98 + b * 0.2).abs(), (b * 0.98 - a * 0.2).abs());
    let rounded = |w: f64, h: f64, r: f64| (u - w + r).max(0.).hypot((v - h + r).max(0.)) - r;
    [rounded(96., 59., 20.), rounded(79., 42., 12.), rounded(58., 25., 11.)]
}

fn striped_panel(trim: f64, inks: [Rgb; 4]) -> Vec<Rgb> {
    sample_drawing(|x, y| {
        let [outer, inner, center] = panel_edges(x, y);
        if outer >= 0. { inks[0] }
        else if center < 0. { inks[3] }
        else if outer >= -trim || inner < 0. { inks[2] }
        else { inks[1] }
    })
}

#[test]
fn a_mixed_edge_and_a_drawn_stripe_can_have_the_same_color() {
    // The light green rim and inset use the same ink. Mixtures along the
    // inset's blue edge resemble the dark green between the two bands.
    let panel = striped_panel(4., [[239., 236., 228.], [95., 143., 82.], [154., 192., 98.], [59., 67., 113.]]);
    let document = automatic(&coarse_jpeg(&panel));
    let regions = document.state().segmentation.as_ref().unwrap();
    let labels = regions.indices.as_ref().unwrap();
    // Sample every band from the blue center to the paper.
    let bands = [119, 190, 208, 215, 230].map(|x| labels[88 * WIDTH + x]);
    for (i, label) in bands.iter().enumerate() {
        assert!(!bands[..i].contains(label), "missing band {bands:?}");
    }
    assert_eq!(regions.counts.len(), bands.len(), "extra ink along a shared edge");
}

#[test]
fn a_two_pixel_rim_survives_shadow_removal() {
    // The gray inset is also the color of a half-covered pixel on the dark
    // panel. Only the second drawing uses that ink along the outer edge.
    for rim in [false, true] {
        let panel = striped_panel(if rim { 2. } else { 0. }, [240., 48., 140., 11.].map(|v| [v; 3]));
        let document = automatic(&coarse_jpeg(&panel));
        let rendered = pixel_colors(&render_4x(&document));
        let (mut wrong, mut total) = (0, 0);
        for ((x, y), rgb) in centers().zip(rendered) {
            // Sample the middle of the rim, halfway between the two edges.
            if (panel_edges(x, y)[0] + 1.).abs() < 0.25 {
                total += 1;
                let gray = (94. ..190.).contains(&rgb[0]);
                if gray != rim { wrong += 1; }
            }
        }
        assert!(wrong * 20 < total, "gray rim {rim}, wrong at {wrong} of {total} positions");
    }
}

#[test]
fn the_rim_of_a_flat_disc_stays_continuous_except_at_a_drawn_opening() {
    // The thin light green ring and the wide band inside use the same ink.
    let [paper, face, rim, center] = [[239., 236., 228.], [95., 143., 82.], [154., 192., 98.], [59., 67., 113.]];
    let local = |x: f64, y: f64| (x - 119.3, y - 87.8);
    for gap in [true, false] {
        let disc = sample_drawing(|x, y| {
            let (u, v) = local(x, y);
            let r = u.hypot(v);
            if r >= 74. { paper }
            else if r < 35. { center }
            else if r < 55. || r >= 72. && !(gap && u > 0. && v.abs() < 8.) { rim }
            else { face }
        });
        let rendered = render_4x(&automatic(&coarse_jpeg(&disc)));
        // Check the entire unbroken ring, then the interior of the cut.
        for (i, color) in rendered.iter().enumerate() {
            let x = ((i % (4 * WIDTH)) as f64 + 0.5) / 4.;
            let y = ((i / (4 * WIDTH)) as f64 + 0.5) / 4.;
            let (u, v) = local(x, y);
            if (u.hypot(v) - 73.).abs() > 0.125 || gap && (u <= 0. || v.abs() >= 6.) { continue; }
            let error = |ink: Rgb| (0..3).map(|k| (ink[k] - color[k]).powi(2)).sum::<f64>();
            let (expected, other) = if gap { (face, rim) } else { (rim, face) };
            assert!(error(expected) < error(paper).min(error(other)), "gap {gap} at ({x}, {y}) gave {color:?}");
        }
    }
}

#[test]
fn a_flat_oval_has_no_kinks_when_jpeg_moves_its_edge() {
    // Map the tilted oval to a unit circle. Each handle should be
    // perpendicular to the radius at its end of the curve.
    let local = |x: f64, y: f64| {
        let (a, b) = (x - 119.3, y - 87.8);
        [(0.98 * a + 0.2 * b) / 99., (0.98 * b - 0.2 * a) / 48.]
    };
    let oval = sample_drawing(|x, y| {
        let [u, v] = local(x, y);
        if u.hypot(v) < 1. { [95., 143., 82.] } else { [239., 236., 228.] }
    });
    let document = automatic(&coarse_jpeg(&oval));
    let geometry = document.presentation_geometry().unwrap();
    assert!(!geometry.cubics.is_empty());
    for curve in &geometry.cubics {
        let [x0, y0, x1, y1, x2, y2, x3, y3] = curve.points;
        for (x, y, hx, hy) in [(x0, y0, x1, y1), (x3, y3, x2, y2)] {
            let [u, v] = local(x, y);
            let [h, k] = local(hx, hy);
            let (dx, dy) = (h - u, k - v);
            assert!((u.hypot(v) - 1.).abs() < 1. / 99., "misplaced knot at {x},{y}");
            assert!((u * dx + v * dy).abs() < 0.1 * dx.hypot(dy), "kink at {x},{y}");
        }
    }
}

#[test]
fn a_sharp_edge_does_not_acquire_a_band_of_jpeg_tones() {
    // A dark disc casts a faint shadow on sloping paper. Compare with
    // a disc whose ink really fades into the paper over nine pixels.
    let radius = 59.;
    let width = |artwork: Vec<Rgb>, ink: f64, paper: f64| {
        let pixels = render_4x(&automatic(&coarse_jpeg(&artwork)));
        // Area divided by circumference gives the average width of the
        // middle half of the transition, in source pixels.
        let quarter = (paper - ink) / 4.;
        let middle = ink + quarter..paper - quarter;
        let count = pixels.iter().filter(|p| middle.contains(&p[0])).count();
        count as f64 / (16. * std::f64::consts::TAU * radius)
    };
    let soft = sample_drawing(|x, y| {
        let d = (x - 119.3).hypot(y - 87.8) - radius;
        [190. - 58. * (0.5 - d / 9.).clamp(0., 1.); 3]
    });
    let fade = width(soft, 132., 190.);
    assert!((3.0..6.0).contains(&fade), "soft width {fade}");

    for (ink, paper, slope, shadow) in [
        (64., 180., [0.04, 0.08], [0., 8.]),
        (32., 242., [0., 0.18], [4., 7.]),
    ] {
        let hard = sample_drawing(|x, y| {
            let (u, v) = (x - 119.3, y - 87.8);
            let light = u * slope[0] + v * slope[1];
            let gray = if u.hypot(v) < radius {
                ink - light
            } else if (u - shadow[0]).hypot(v - shadow[1]) < radius {
                paper - 14. + light
            } else {
                paper + light
            };
            [gray; 3]
        });
        let edge = width(hard, ink, paper);
        assert!(edge < 0.25, "sharp width {edge} for ink {ink}");
    }
}
