use openvector::{image_document::ImageDocument, palette::CoreSession};
use serde_json::{json, Value};

#[test]
fn automatic_shading_is_exported_by_region_and_replaced_on_edit() {
    use openvector::export_options::ExportOptions;
    let mut doc = ImageDocument::new(CoreSession::default());
    let pixels: Vec<_> = (0..128*96).flat_map(|i| {
        let x = (i % 128) as u8;
        [80, 60 + x/2, 20 + x, 255]
    }).collect();
    doc.set_source(128, 96, &pixels, false, 0.).unwrap();
    let auto = doc.run_automatic(&json!({"extension":".png"})).unwrap();
    let opts = ExportOptions::default();
    let svg = doc.export_svg(&opts).unwrap();
    assert!(svg.contains("<linearGradient"));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shading.svg");
    assert_eq!(doc.save_vector_file(&path, &opts, None).unwrap().status, 0);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), svg);
    let pdf = doc.export_pdf(&opts).unwrap();
    let path = dir.path().join("shading.pdf");
    assert_eq!(doc.save_vector_file(&path, &opts, None).unwrap().status, 0);
    assert_eq!(std::fs::read(path).unwrap(), pdf);
    assert_eq!(String::from_utf8_lossy(&pdf).matches("/ShadingType 2").count(),
        svg.matches("<linearGradient").count());
    doc.begin_editing_for_output().unwrap();
    for gesture in [
        json!({"phase":"select","tool":"pencil"}),
        json!({"phase":"color","color":[1.,0.,0.,1.]}),
        json!({"phase":"press","point":[12,12],"buttons":1}),
        json!({"phase":"release","point":[12,12],"buttons":0}),
    ] { doc.grouped_gesture(&gesture).unwrap(); }
    doc.finish_editing(&Value::Object(auto.settings.to_json()), None).unwrap();
    assert!(!doc.export_svg(&opts).unwrap().contains("<linearGradient"));
    assert!(!String::from_utf8_lossy(&doc.export_pdf(&opts).unwrap()).contains("/Shading"));
}

#[test]
fn regenerated_palette_is_marked_by_the_gui_selection_path() {
    let mut pixels = vec![0u8; 48 * 48 * 4];
    for y in 8..40 { for x in 8..40 {
        let offset = (y * 48 + x) * 4;
        pixels[offset + 2] = 255; pixels[offset + 3] = 128;
    }}
    let mut doc = ImageDocument::new(CoreSession::default());
    doc.set_source(48, 48, &pixels, true, 0.0).unwrap();
    let original = doc.run_automatic(&json!({"extension":".png"})).unwrap();
    let mut controls = Value::Object(original.settings.to_json());
    controls["lower"] = json!(3); controls["upper"] = json!(3);
    doc.run_task("palette", &controls, None).unwrap();
    let palette: Vec<f32> = doc.state().palettes[3].chunks_exact(4)
        .flat_map(|color| color.iter().rev().map(|v| (((*v as f64 * 65535.0 + 0.5).floor()) / 65535.0) as f32))
        .collect();
    assert_ne!(palette, original.settings.palette);
    controls["palette"] = json!(palette);
    controls["paletteMode"] = json!(1);
    doc.remember_generated_palette(1, &palette);
    for stage in ["segmentation", "smoothing", "fitting"] {
        doc.run_task(stage, &controls, None).unwrap();
    }
    let geometry = doc.presentation_geometry().unwrap();
    assert!(geometry.regions.iter().any(|region| region.bgra[2] >= 250 && (120..=135).contains(&region.bgra[3])),
        "generated translucent red should be straight in the output");
}


#[test]
fn grouped_gui_editing_keeps_straight_automatic_colors() {
    let mut pixels = vec![0u8; 48 * 48 * 4];
    for y in 8..40 { for x in 8..40 {
        let offset = (y * 48 + x) * 4;
        pixels[offset + 2] = 255; pixels[offset + 3] = 128;
    }}
    let mut doc = ImageDocument::new(CoreSession::default());
    doc.set_source(48, 48, &pixels, true, 0.0).unwrap();
    let result = doc.run_automatic(&json!({"extension":".png"})).unwrap();
    let initial = doc.begin_editing_for_output().unwrap();
    let offset = (20 * initial.width + 20) * 4;
    assert_eq!(&initial.bgra[offset..offset+4], &[0,0,255,128]);
    doc.grouped_gesture(&json!({"phase":"select","tool":"pencil"})).unwrap();
    doc.grouped_gesture(&json!({"phase":"color","color":[0.0,0.25,0.8,0.5]})).unwrap();
    doc.grouped_gesture(&json!({"phase":"press","point":[10,10],"buttons":1})).unwrap();
    doc.grouped_gesture(&json!({"phase":"move","point":[14,10],"buttons":1})).unwrap();
    doc.grouped_gesture(&json!({"phase":"release","point":[14,10],"buttons":0})).unwrap();
    let edited = doc.editing_state().unwrap().bgra;
    assert_ne!(edited, initial.bgra);
    assert_eq!(doc.grouped_undo_edit().unwrap().bgra, initial.bgra);
    assert_eq!(doc.grouped_redo_edit().unwrap().bgra, edited);
    doc.finish_editing(&Value::Object(result.settings.to_json()), None).unwrap();
    let geometry = doc.presentation_geometry().unwrap();
    assert!(geometry.regions.iter().any(|r| r.bgra[2] >= 250 && (120..=135).contains(&r.bgra[3])));
}

#[test]
fn previewing_an_uncached_palette_keeps_the_fitted_region_map() {
    let mut doc = ImageDocument::new(CoreSession::default());
    let mut pixels = vec![255; 48 * 48 * 4];
    for y in 8..40 {
        for x in 8..40 {
            let i = 4 * (48 * y + x);
            pixels[i..i+4].copy_from_slice(&[25, 90, 200, 255]);
        }
    }
    doc.set_source(48, 48, &pixels, false, 2.0).unwrap();
    let auto = doc.run_automatic(&json!({"extension":".png"})).unwrap();
    let labels = doc.state().segmentation.as_ref().unwrap().indices.clone();
    let mut settings = Value::Object(auto.settings.to_json());
    settings["advanced"] = true.into();
    let palette = doc.preview_palette(&settings, 13).unwrap();
    assert_eq!(palette.len(), 13 * 4);
    assert_eq!(doc.state().segmentation.as_ref().unwrap().indices, labels);
    assert!(doc.presentation_geometry().is_some());
}

#[test]
fn explicit_segmentation_after_local_paint_reuses_only_the_configured_result() {
    let mut doc = ImageDocument::new(CoreSession::default());
    let pixels: Vec<u8> = (0..48*32).flat_map(|p| {
        if p % 48 < 24 { [16, 30, 180, 255] } else { [90, 200, 10, 255] }
    }).collect();
    doc.set_source(48, 32, &pixels, false, 0.).unwrap();
    let automatic = doc.run_automatic(&json!({"extension":".png"})).unwrap();
    let controls = Value::Object(automatic.settings.to_json());
    assert!(doc.run_task("segmentation", &controls, None).unwrap().did_work);
    assert!(!doc.run_task("segmentation", &controls, None).unwrap().did_work);
    let mut stages = Vec::new();
    let mut record = |stage: &str, result: &openvector::image_document::TaskResult, _: &openvector::image_document::AutomaticSelection| {
        if stage == "segmentation" { stages.push(result.did_work); }
        Ok(())
    };
    doc.run_automatic_with_observers(&json!({"extension":".png"}), None, Some(&mut record)).unwrap();
    assert_eq!(stages, [true]);
}
