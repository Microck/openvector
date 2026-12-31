//! Native document cache, live core and controller lifetimes.
use crate::{document_controls::*,palette::{CoreSession,PreparedPaletteAnalysis,AnalysisControls,AnalyzedPalette},image_resize::{OwnedImage,reduce_working_image},image_pipeline::{prepare_original_image,analyze_prepared_image,ImageState,AnalyzedImage},image_preparation::{composite_source_image,filter_prepared_image},settings::{resolve_parameters,NUMERIC_DATA},segmentation_state::{PaintSelection,SegmentationState,SegmentationSnapshot},region_data::Raster,contours::{Geometry,ContourInput,extract_contours},contour_smoothing::{SmoothedContours,SmoothContourInput,smooth_with_corner_policy},contour_fitting::{ContourFitter,FittedGeometry,FitterSnapshot,FittingParameters},vector_output::{OutputShapes,assemble_output_shapes},segmentation_editor::{SegmentationEditor,EditorSnapshot,EditorCheckpoint},background_editor::{BackgroundEditor,BackgroundSnapshot},editor_input::EditorPointer,jpeg_input::JpegQuantization};
use crate::jpeg_partition::PartitionProposal;
use serde_json::{Value,json};
use std::sync::{Arc,atomic::{AtomicBool,Ordering}};
/// Reserved callback control signal, equivalent to requesting cancellation at
/// the current checkpoint. Other observer errors propagate without setting it.
pub const CANCEL_TASK:&str="Document task was cancelled.";
fn observer_result<T>(cancel:&AtomicBool,result:Result<T,String>)->Result<T,String>{
    if result.as_ref().is_err_and(|error|error==CANCEL_TASK){cancel.store(true,Ordering::Relaxed)}
    result
}
#[derive(Clone,Debug)]
pub struct DocumentSource{pub width:usize,pub height:usize,pub bgra:Vec<u8>,pub has_alpha:bool,pub shadow_control:f64,pub jpeg_block_span:Option<usize>,pub jpeg_quantization:Option<Arc<JpegQuantization>>}
#[derive(Clone,Debug,Default)]
pub struct DocumentClassification{pub category:i32,pub quality:i32,pub palette_mode:i32,pub color_count:i32}
#[derive(Clone,Debug,Default)]
pub struct StageKeys{pub palette:String,pub reserved_c0:String,pub segmentation:String,pub segmentation_edits:String,pub smoothing:String,pub fitting:String}
#[derive(Clone,Debug)]
pub struct DocumentFitting{pub complete:bool,pub geometry:FittedGeometry,pub cubic_availability:Vec<u8>,pub output_chains:Option<OutputShapes>,pub paints:crate::region_gradient::RegionPaints}
/// Host-supplied output sizing, clock text and device metrics; omitted values
/// retain the serializer's native defaults.
#[derive(Clone,Debug,Default)]
pub struct DocumentExportEnvironment{pub output_size:Option<(i64,i64)>,pub creation_date:Option<String>,pub reference_device:Option<crate::emf::EmfDevice>}
#[derive(Clone,Debug)]
pub struct DocumentSnapshot{pub original:OwnedImage,pub source:OwnedImage,pub working:OwnedImage,pub settings:DocumentSettings,pub classification:DocumentClassification,pub parameters:Value,pub stage_keys:StageKeys,pub completed:[u8;25],pub scores:[f32;25],pub palettes:Vec<Vec<f32>>,pub segmentation:Option<SegmentationSnapshot>,pub contours:Option<Geometry>,pub smoothing:Option<SmoothedContours>,pub fitting:Option<DocumentFitting>,pub processed:bool,pub status:u32,pub progress:i32,pub cancelled:bool,pub random_state:u32}
#[derive(Clone,Debug)]
pub struct DocumentProgress{pub stage:&'static str,pub phase:i32,pub substep:i32,pub counter:i32,pub fraction:f64,pub percent:i32,pub color_count:Option<usize>,pub iteration:Option<usize>}
pub type DocumentObserver<'a>=dyn FnMut(&DocumentProgress,&DocumentSnapshot)->Result<(),String>+'a;
#[derive(Clone,Debug)]
pub struct TaskResult{pub did_work:bool,pub settings:DocumentSettings,pub state:DocumentSnapshot,pub analysis:Option<AnalyzedImage>}
#[derive(Clone,Debug)]
pub struct AutomaticSelection{pub settings:DocumentSettings,pub palette_count:Option<usize>,pub recommended_background_mode:i32}
pub type DocumentStageObserver<'a>=dyn FnMut(&str,&TaskResult,&AutomaticSelection)->Result<(),String>+'a;
#[derive(Clone,Debug)]
pub struct AutomaticResult{pub settings:DocumentSettings,pub palette_count:Option<usize>,pub source_alpha_type:u8,pub recommended_background_mode:i32,pub state:DocumentSnapshot}
pub struct ImageDocument{jpeg_block_span:Option<usize>,jpeg_quantization:Option<Arc<JpegQuantization>>,recovered_mean_variance:Option<f64>,session:CoreSession,state:DocumentSnapshot,palette_raster:Arc<OwnedImage>,candidates:Vec<Option<AnalyzedPalette>>,shadowing:bool,cluster_colors:bool,shadow_control:Option<i32>,source_alpha_type:Option<u8>,cancel:Arc<AtomicBool>,fitter:Option<ContourFitter>,region_identity:u64,fitter_identity:u64,region_palette:Option<Vec<f32>>,editor:Option<SegmentationEditor>,committed_editing:Option<EditorCheckpoint>,background:BackgroundEditor,pointer:EditorPointer,automatic_premultiplied_colors:bool,segmentation_palette_premultiplied:bool,paint_selection:PaintSelection,automatic_palettes:Vec<(i32,Vec<f32>)>}
fn palette_bytes(palette: &[f32]) -> Vec<[u8; 4]> {
    palette.as_chunks::<4>().0.iter()
        .map(|c| std::array::from_fn(|i| (c[i] * 255.).round() as u8)).collect()
}

/// Edge pixels can legitimately fall between palette entries. Count a mismatch
/// only when coverage cannot explain its color, or every palette entry misses
/// by more than the local contrast plus one byte. A majority keeps small details from switching
/// a mostly flat drawing to an unrestricted palette.
fn fixed_palette_misses_shading(image: &OwnedImage, palette: &[f32]) -> bool {
    let colors = palette_bytes(palette);
    // At an opaque pixel each channel and its complement must be attainable
    // from a coverage-weighted mixture of the premultiplied palette entries.
    let mut lower = [255; 3];
    let mut upper = [0; 3];
    for color in &colors {
        for channel in 0..3 {
            lower[channel] = lower[channel].min(color[channel].saturating_add(255 - color[3]));
            upper[channel] = upper[channel].max(color[channel]);
        }
    }
    let (mut missed, mut visible) = (0usize, 0usize);
    for y in 1..image.height.saturating_sub(1) {
        for x in 1..image.width.saturating_sub(1) {
            let index = y * image.width + x;
            let pixel = &image.bgra[4 * index..4 * index + 4];
            if pixel[3] == 0 { continue; }
            visible += 1;
            if pixel[3] != 255 { continue; }
            // Allow two percent for palette quantization near the color bounds.
            if (0..3).any(|ch| pixel[ch].saturating_add(5) < lower[ch]
                || pixel[ch] > upper[ch].saturating_add(5)) {
                missed += 1;
                continue;
            }
            let contrast = [index - 1, index + 1, index - image.width, index + image.width]
                .into_iter().flat_map(|n| pixel.iter().zip(&image.bgra[4*n..4*n+4]))
                .map(|(a,b)| a.abs_diff(*b)).max().unwrap_or(0);
            let tolerance = contrast.saturating_add(1);
            if !colors.iter().any(|c| c.iter().zip(pixel).all(|(a,b)| a.abs_diff(*b) <= tolerance)) {
                missed += 1;
            }
        }
        let remaining = (image.height - 2 - y) * image.width.saturating_sub(2);
        let covered = visible - missed;
        if missed > covered + remaining { return true; }
        if covered >= missed + remaining { return false; }
    }
    missed > visible / 2
}
/// A palette with enough entries can reproduce this raster without quantization.
fn exact_palette_replacement(image: &OwnedImage, palette: &[f32]) -> Option<Vec<f32>> {
    let current = palette_bytes(palette);
    let mut observed = Vec::new();
    for &pixel in image.bgra.as_chunks::<4>().0 {
        if !observed.contains(&pixel) {
            if observed.len() == current.len() { return None; }
            observed.push(pixel);
        }
    }
    let mut missing = observed.iter().filter(|c| !current.contains(c)).peekable();
    missing.peek()?;
    let mut replacement = palette.to_vec();
    for (i, color) in current.iter().enumerate() {
        if !observed.contains(color) || current[..i].contains(color) {
            let Some(ink) = missing.next() else { break };
            replacement[4*i..4*i+4].copy_from_slice(&ink.map(|b| f32::from(b) / 255.));
        }
    }
    Some(replacement)
}
/// An antialiased fringe may map to transparent. Add paint only when an entire
/// connected feature would disappear and its reconstruction pays for the color.
fn missing_visible_ink(image: &OwnedImage, palette: &[f32], color_cost: f64) -> Option<[u8; 4]> {
    const VISIBILITY_FLOOR: u8 = 10; // Separate visible features across faint antialiasing fringes.
    if !palette.as_chunks::<4>().0.iter().any(|c| c[3] == 0.) { return None; }

    let colors = palette_bytes(palette);
    let distance = |a: &[u8; 4], b: &[u8; 4]| -> u32 {
        a.iter().zip(b).map(|(&a, &b)| u32::from(a.abs_diff(b)).pow(2)).sum()
    };
    let pixels = image.bgra.as_chunks::<4>().0;
    let support: Vec<i32> = pixels.iter().map(|px| i32::from(px[3] > VISIBILITY_FLOOR)).collect();
    let (labels, regions) = crate::region_data::rebuild_connected_regions(image.width, &image.bgra, &support, None);
    let mut represented = vec![false; regions.len()];
    for (px, &label) in pixels.iter().zip(&labels) {
        let present = &mut represented[label as usize];
        if px[3] > VISIBILITY_FLOOR && !*present {
            let nearest = colors.iter().min_by_key(|c| distance(px, c)).unwrap();
            *present = nearest[3] > VISIBILITY_FLOOR;
        }
    }

    let mut lost = std::collections::BTreeMap::<[u8; 4], u64>::new();
    for (px, &label) in pixels.iter().zip(&labels) {
        if px[3] > VISIBILITY_FLOOR && !represented[label as usize] {
            *lost.entry(*px).or_default() += 1;
        }
    }
    let (&ink, _) = lost.iter().max_by_key(|(px, n)| **n * u64::from(px[3]).pow(2))?;
    let mut total_error = 0u64;
    let mut recovered_error = 0u64;
    for (px, &label) in pixels.iter().zip(&labels) {
        if px[3] == 0 { continue; }
        let error = colors.iter().map(|c| distance(px, c)).min().unwrap();
        total_error += u64::from(error);
        if !represented[label as usize] {
            recovered_error += u64::from(error.saturating_sub(distance(px, &ink)));
        }
    }
    // Use the palette scorer's log-error units for normalized BGRA channels.
    let log_error = |s: u64| libm::log10(1. + s as f64 / 65025.);
    (log_error(total_error) - log_error(total_error - recovered_error) > color_cost).then_some(ink)
}
fn presentation_color(mut bgra:[u8;4],premultiplied:bool)->[u8;4] {
    if premultiplied {
        let alpha=u32::from(bgra[3]);
        for channel in &mut bgra[..3] {
            *channel = (u32::from(*channel) * 255 + alpha / 2).checked_div(alpha).unwrap_or(0).min(255) as u8;
        }
    }
    bgra
}
impl ImageDocument{
    pub fn new(session:CoreSession)->Self{
        let mut parameters=NUMERIC_DATA["constructor"].clone();parameters["usePalette"]=json!(false);parameters["shadowing"]=json!(true);parameters["clusterColors"]=json!(true);
        let state=DocumentSnapshot{original:OwnedImage::default(),source:OwnedImage::default(),working:OwnedImage::default(),settings:DocumentSettings::default(),classification:DocumentClassification{category:-1,..Default::default()},parameters,stage_keys:StageKeys::default(),completed:[0;25],scores:[1e10;25],palettes:vec![Vec::new();25],segmentation:None,contours:None,smoothing:None,fitting:None,processed:false,status:0,progress:0,cancelled:false,random_state:session.random_state()};
        Self{jpeg_block_span:None,jpeg_quantization:None,recovered_mean_variance:None,session,state,palette_raster:Arc::default(),candidates:vec![None;25],shadowing:true,cluster_colors:true,shadow_control:None,source_alpha_type:None,cancel:Arc::new(AtomicBool::new(false)),fitter:None,region_identity:0,fitter_identity:0,region_palette:None,editor:None,committed_editing:None,background:BackgroundEditor::default(),pointer:EditorPointer{previous_point:[-1.0,-1.0]},automatic_premultiplied_colors:false,segmentation_palette_premultiplied:false,paint_selection:PaintSelection::Configured,automatic_palettes:Vec::new()}
    }
    pub fn snapshot(&self)->DocumentSnapshot{self.refresh_snapshot(self.state.clone())}
    /// Stage observers can change shared cancellation or random state without
    /// changing the owned image data. Refresh those fields when reusing a snapshot.
    pub(crate) fn refresh_snapshot(&self,mut state:DocumentSnapshot)->DocumentSnapshot{state.random_state=self.session.random_state();state.cancelled=self.cancel.load(Ordering::Relaxed);state}
    /// Read-only exporter view; unlike snapshot this does not clone raster or geometry storage.
    pub fn state(&self)->&DocumentSnapshot{&self.state}
    /// Output projection for an unedited automatic trace. The numeric engine
    /// retains reference-compatible premultiplied colors internally; formats
    /// and the viewer consume straight RGB plus alpha.
    pub fn presentation_geometry(&self)->Option<std::borrow::Cow<'_, FittedGeometry>>{
        let geometry=&self.state.fitting.as_ref().filter(|f|f.complete)?.geometry;
        if !self.automatic_premultiplied_colors { return Some(std::borrow::Cow::Borrowed(geometry)); }
        let mut straight=geometry.clone();
        for region in &mut straight.regions {
            region.bgra=presentation_color(region.bgra,true);
        }
        Some(std::borrow::Cow::Owned(straight))
    }
    /// Match the output geometry's color space in serializers that name colors
    /// from the palette (notably DXF layer tables).
    pub fn presentation_palette(&self,geometry:&FittedGeometry)->Vec<f32>{
        let palette=self.state.segmentation.as_ref().map_or(&[][..],|s|s.palette.as_slice());
        if self.automatic_palettes.is_empty()&&!self.segmentation_palette_premultiplied{return palette.to_vec();}
        // The mutable settings palette can differ from fitted edited regions.
        // DXF layer names must correspond to the exact colors it draws.
        let mut seen=std::collections::HashSet::new();
        let mut output=Vec::new();
        for region in &geometry.regions{
            if seen.insert(region.bgra){output.extend(region.bgra.map(|byte|byte as f32/255.0));}
        }
        output
    }
    /// Remember a palette selected directly from engine analysis, independently
    /// of the current geometry. Call only for engine-produced colors.
    pub fn remember_generated_palette(&mut self,mode:i32,palette:&[f32]){
        if !self.automatic_palettes.iter().any(|(m,p)|*m==mode&&p==palette){
            self.automatic_palettes.push((mode,palette.to_vec()));
        }
    }
    /// Explicit saved checkpoint presence, distinct from applied segmentation edits.
    pub fn has_committed_edits(&self)->bool{self.committed_editing.as_ref().is_some_and(|checkpoint|!checkpoint.undo.is_empty())}
    /// False when palette analysis has replaced the committed region map with
    /// tentative labels. The segmentation stage key keeps its native value
    /// then, so a matching key alone does not prove that the regions exist.
    pub fn has_current_regions(&self) -> bool { self.region_palette.is_some() }
    pub fn has_applied_edits(&self)->bool{!self.state.stage_keys.segmentation_edits.is_empty()}
    pub fn editing_changed(&self)->bool{self.editor.as_ref().is_some_and(|editor|!editor.matches_active_checkpoint(self.committed_editing.as_ref()))}
    fn save_editing_checkpoint(&mut self){self.committed_editing=self.editor.as_ref().map(|editor|editor.history_checkpoint())}
    pub fn cancellation_handle(&self)->Arc<AtomicBool>{self.cancel.clone()}
    pub fn request_cancel(&self){self.cancel.store(true,Ordering::Relaxed)}
    pub fn reset(&mut self){let settings=self.state.settings.clone();let mut classification=self.state.classification.clone();classification.category=-1;let session=self.session.clone();let mut replacement=Self::new(session);replacement.state.settings=settings;replacement.state.classification=classification;std::mem::swap(&mut replacement.background,&mut self.background);replacement.background.revert();replacement.background.finish();replacement.pointer.previous_point=self.pointer.previous_point;replacement.cancel=self.cancel.clone();replacement.cancel.store(false,Ordering::Relaxed);*self=replacement}
    pub fn set_source(&mut self,width:usize,height:usize,bgra:&[u8],has_alpha:bool,shadow_control:f64)->Result<(),String>{let original=prepare_original_image(width,height,bgra,has_alpha)?;if !shadow_control.is_finite()||shadow_control.fract()!=0.0||shadow_control<i32::MIN as f64||shadow_control>i32::MAX as f64{return Err("Document source shadowControl must be an explicit signed int32 integer.".into())}self.reset();self.install_source(original,shadow_control as i32);Ok(())}
    pub fn set_decoded_source(&mut self,image:&crate::pixel_input::DecodedImage,shadow_control:f64)->Result<(),String>{
        if image.jpeg_block_span == Some(0) { return Err("JPEG block span must be positive.".into()); }
        self.set_source(image.width,image.height,&image.bgra,image.has_alpha,shadow_control)?;
        self.jpeg_block_span=image.jpeg_block_span;self.jpeg_quantization=image.jpeg_quantization.clone();
        Ok(())
    }
    fn install_source(&mut self,original:OwnedImage,shadow_control:i32){self.state.source=original.clone();self.state.original=original;self.shadow_control=Some(shadow_control);self.state.parameters["shadowControl"]=json!(shadow_control)}
    /// Replace an oversized source with the native recommended raster. Like a
    /// new source, this drops derived processing/editing state, not controls.
    /// The source-alpha classification is the exception: native classifies the
    /// loaded raster eagerly (document+0x14c) and its shrink wrapper 0x468e30
    /// never clears it, so a binary-alpha source stays binary even when block
    /// averaging produces partial alpha (evidence/native-alpha-cache-20261021).
    pub fn shrink_source(&mut self)->bool{
        let Some(original)=crate::image_resize::shrink_source_image(&self.state.original)else{return false};
        let shadow_control=self.shadow_control.expect("loaded source has shadow control");
        let source_alpha_type=self.source_alpha_type();
        self.reset();self.install_source(original,shadow_control);self.source_alpha_type=Some(source_alpha_type);true
    }
    /// Explicit control preload for source/profile selection, not a processing completion.
    pub fn commit_settings(&mut self,input:&Value)->Result<(),String>{self.state.settings=read_document_settings(input).map_err(|e|e.to_string())?;Ok(())}
    pub fn clear_committed_palette(&mut self){self.state.settings.palette.clear()}
    pub fn cancel_load(&mut self){let status=self.state.status;self.clear_committed_palette();self.reset();self.state.status=status}
    pub fn run_batch_load(&mut self,input:&Value,load:impl FnOnce()->Result<DocumentSource,String>)->Result<(),String>{
        let settings=self.batch_settings(&read_batch_controls(input).map_err(|e|e.to_string())?)?;
        if self.state.original.width!=0{self.state.settings=settings.clone()}
        self.clear_committed_palette();self.reset();
        let result=(||{
            let source=load()?;
            if source.jpeg_block_span == Some(0) { return Err("JPEG block span must be positive.".into()); }
            let original=prepare_original_image(source.width,source.height,&source.bgra,source.has_alpha)?;
            let control=source.shadow_control;
            if !control.is_finite()||control.fract()!=0.0||control<i32::MIN as f64||control>i32::MAX as f64{return Err("Document source shadowControl must be an explicit signed int32 integer.".into())}
            self.install_source(original,control as i32);self.jpeg_block_span=source.jpeg_block_span;self.jpeg_quantization=source.jpeg_quantization;
            self.state.settings=settings;Ok(())
        })();
        if result.is_err(){self.state.status=1}result
    }
    fn begin_task(&mut self){self.cancel.store(false,Ordering::Relaxed);self.state.cancelled=false;self.state.progress=0}
    fn notify(&mut self,event:DocumentProgress,observer:&mut Option<&mut DocumentObserver>)->Result<(),String>{
        self.state.progress=event.percent;
        if let Some(callback)=observer.as_deref_mut(){
            self.state.random_state=self.session.random_state();
            self.state.cancelled=self.cancel.load(Ordering::Relaxed);
            observer_result(&self.cancel,callback(&event,&self.state))?;
        }
        if self.cancel.load(Ordering::Relaxed){return Err(CANCEL_TASK.into())}
        Ok(())
    }
    fn apply_profile(&mut self,settings:&DocumentSettings,mut parameters:Value){if let Some(shadowing)=parameters["shadowing"].as_bool(){self.shadowing=shadowing;self.cluster_colors=parameters["clusterColors"].as_bool().unwrap_or(self.cluster_colors)}parameters["shadowing"]=json!(self.shadowing);parameters["clusterColors"]=json!(self.cluster_colors);if let Some(c)=self.shadow_control{parameters["shadowControl"]=json!(c)}let use_palette=matches!(settings.palette_mode,0|1);parameters["usePalette"]=json!(use_palette);self.state.parameters=parameters;if use_palette && self.paint_selection!=PaintSelection::Local{if let Some(segmentation)=self.state.segmentation.as_mut(){segmentation.palette=settings.palette.clone()}}}
    // The paint fit needs the same matte as preprocessing, before the
    // denoiser can turn separate marks into a continuous gradient.
    fn unfiltered_source(&self, settings: &DocumentSettings) -> std::borrow::Cow<'_, OwnedImage> {
        let original = &self.state.original;
        if matches!(settings.background_mode, 1 | 2) {
            let color = settings.background.map(f64::from);
            std::borrow::Cow::Owned(composite_source_image(
                original.width,
                original.height,
                &original.bgra,
                true,
                &color,
            ))
        } else {
            std::borrow::Cow::Borrowed(original)
        }
    }

    fn prepare_source(&mut self, settings: &DocumentSettings) -> Result<(), String> {
        let composed = self.unfiltered_source(settings).into_owned();
        let mode = self.state.parameters["Preprocessor::filter_type"].as_f64().unwrap_or(0.0) as u32;
        let amount = self.state.parameters["Preprocessor::reduce_noise_order"].as_f64().unwrap_or(0.0) as u32;
        // A filter that finds no noise can only blur drawn edges, and the paint fit then
        // takes the blur for thin shapes of their own.
        let clean = self.paint_selection == PaintSelection::Local && !crate::image_preparation::is_noisy(&composed);
        self.state.source = filter_prepared_image(composed, if clean { 0 } else { mode }, amount)?;
        self.recovered_mean_variance = None;
        self.state.processed = mode != 0;
        Ok(())
    }
    fn prepare_segmentation_source(&mut self, settings: &DocumentSettings) -> Result<Option<PartitionProposal>, String> {
        let image = &self.state.original;
        let mut proposal = None;
        if self.paint_selection == PaintSelection::Local && let Some(block_span) = self.jpeg_block_span {
            // Recover opaque JPEG paint before both the region search and the
            // curve fit. Filtering it again can erase faint strokes.
            if let Some((bgra, noise)) = self.jpeg_quantization.as_ref()
                .and_then(|q| q.restore_shading(image, &self.cancel))
            {
                self.state.source = OwnedImage { width: image.width, height: image.height, bgra };
                self.recovered_mean_variance = Some(noise.mean_variance);
                self.state.processed = true;
                return Ok(Some(PartitionProposal::Shading(noise)));
            }
            if self.cancel.load(Ordering::Relaxed) { return Err(CANCEL_TASK.into()); }
            proposal = crate::jpeg_partition::local_partition_pixels(
                image.width, image.height, &image.bgra, block_span,
            ).map(|pixels| PartitionProposal::Plateaus { pixels, block_span });
        }
        self.prepare_source(settings)?;
        Ok(proposal)
    }
    fn parameters(settings:&DocumentSettings,stage:&str)->Result<Value,String>{let categories=["photograph","artwork-with-blending","artwork-without-blending"];let levels=["high","medium","low"];if !settings.advanced{return resolve_parameters(&json!({"stage":stage,"mode":"basic","category":categories.get(settings.category as usize).copied().unwrap_or("unclassified"),"quality":levels.get(settings.quality as usize)}))}let mut p=json!({"stage":stage,"mode":"advanced"});match stage{"palette"=>{p["colorSensitivity"]=json!(levels[settings.sensitivity as usize]);p["antiAlias"]=json!(settings.anti_alias)},"segmentation"=>{p["complexity"]=json!(settings.complexity);p["minimumPixels"]=json!(settings.minimum_pixels);p["artifactRejection"]=json!(["none","moderate","aggressive"][settings.artifact_rejection as usize]);p["clusterColors"]=json!(settings.cluster_colors)},_=>{p["smoothness"]=json!(settings.smoothness);p["curveComplexity"]=json!(settings.curve_complexity);p["detectCorners"]=json!(settings.detect_corners);p["antiAlias"]=json!(settings.smoothing_anti_alias)}}resolve_parameters(&p)}
    fn key(&self,stage:&str,settings:&DocumentSettings)->Result<String,String>{Ok(match stage{"palette"=>document_palette_key(settings),"segmentation"=>document_segmentation_key(settings),"smoothing"=>document_smoothing_key(settings,&self.state.stage_keys.segmentation_edits),"fitting"=>document_fitting_key(settings,&self.state.stage_keys.segmentation_edits),_=>return Err("Document task stage must be classification, palette, segmentation, smoothing or fitting.".into())})}
    fn current_key(&self,stage:&str)->&str{match stage{"palette"=>&self.state.stage_keys.palette,"segmentation"=>&self.state.stage_keys.segmentation,"smoothing"=>&self.state.stage_keys.smoothing,_=>&self.state.stage_keys.fitting}}
    fn palette_range(input:&Value)->Result<(usize,usize),String>{let read=|name:&str|input[name].as_f64().filter(|v|v.fract()==0.0&&(2.0..=24.0).contains(v)).map(|v|v as usize).ok_or_else(||format!("Document {name} must be an integer from 2 through 24."));let lower=read("lower")?;Ok((lower,lower.max(read("upper")?)))}
    fn palette_controls(&self)->AnalysisControls{let p=&self.state.parameters;AnalysisControls{width:self.state.working.width,height:self.state.working.height,bins:if p["PaletteFinder::use_16_hist_bins"].as_f64()!=Some(0.0){16}else{8},connected:p["PaletteFinder::use_26_connected_peaks"].as_f64()!=Some(0.0),anti_alias:p["Shared::is_anti_aliased"].as_f64()!=Some(0.0),cost_per_color:p["PaletteFinder::cost_per_color"].as_f64().unwrap_or(f64::NAN),edge_scale:p["EdgeImage::edge_weight_scale"].as_f64().unwrap_or(f64::NAN),edge_floor:p["EdgeImage::edge_weight_floor"].as_f64().unwrap_or(f64::NAN)}}
    fn finish_task(&mut self,settings:DocumentSettings){self.state.status=0;self.state.progress=100;self.state.settings=settings;self.save_editing_checkpoint()}
    /// Classification and vector continuations check cancellation after progress 100,
    /// before copying document-owned settings and both editing histories.
    fn finish_cancellable_task(&mut self,settings:DocumentSettings)->bool{
        self.state.progress=100;
        if self.cancel.load(Ordering::Relaxed){self.state.status=2;false}
        else{self.finish_task(settings);true}
    }
    pub fn analyze(&mut self,input:&Value,observer:Option<&mut DocumentObserver>)->Result<DocumentSnapshot,String>{let settings=read_document_settings(input).map_err(|e|e.to_string())?;let (lower,last)=Self::palette_range(input)?;self.analyze_settings(settings,lower,last,observer)?;Ok(self.snapshot())}
    fn analyze_settings(&mut self,settings:DocumentSettings,lower:usize,last:usize,mut observer:Option<&mut DocumentObserver>)->Result<(),String>{let parameters=Self::parameters(&settings,"palette")?;if parameters["Shared::is_anti_aliased"].as_f64()!=Some(0.0)&&(self.state.original.width<2||self.state.original.height<2){return Err("Anti-alias document analysis needs dimensions of at least 2 by 2.".into())}self.begin_task();self.apply_profile(&settings,parameters);let key=document_palette_key(&settings);let changed=key!=self.state.stage_keys.palette;if changed{self.state.completed.fill(0)}self.state.stage_keys.palette=key;let work=changed||(lower..=last).any(|n|self.state.completed[n]==0);
        if work{self.prepare_source(&settings)?;let source=&self.state.source;self.state.working=reduce_working_image(source.width,source.height,&source.bgra,self.state.parameters["Shared::is_anti_aliased"].as_f64()!=Some(0.0),true);let prepared=PreparedPaletteAnalysis::from_prepared(&self.state.working.bgra,self.palette_controls());let session=self.session.clone();// Keep candidate colors tied to the raster they were measured on. Later
            // stages replace the working image while palette candidates stay cached.
            self.palette_raster = Arc::new(self.state.working.clone());
            let raster = Arc::clone(&self.palette_raster);
            let pixels = raster.bgra.as_slice();
            for count in lower..=last{if self.state.completed[count]!=0{continue}let candidate=prepared.evaluate(&session,pixels,count,Some(&mut|iteration,palette,indices|{let width=self.state.working.width;let height=self.state.working.height;let map=self.state.segmentation.get_or_insert_with(||SegmentationSnapshot{width,height,indices:None,palette:Vec::new(),counts:Vec::new(),color_indices:Vec::new()});if map.width!=width||map.height!=height{map.indices=None}map.width=width;map.height=height;map.palette=palette.to_vec();if let Some(indices)=indices{map.indices=Some(indices.to_vec())}let fraction=((iteration as f64*5.0*0.04).min(1.0)+(count-lower) as f64)*(1.0/(last-lower+1) as f64);self.notify(DocumentProgress{stage:"palette",phase:0,substep:0,counter:iteration as i32,fraction,percent:(fraction*100.0+0.5).trunc() as i32,color_count:Some(count),iteration:Some(iteration)},&mut observer)}))?;
                let map=self.state.segmentation.as_mut().expect("refinement publishes live map");map.indices=Some(candidate.generated.indices.clone());map.palette=candidate.generated.palette.clone();self.state.palettes[count]=candidate.generated.palette.chunks_exact(4).flat_map(|c|c.iter().rev().copied()).collect();self.state.scores[count]=candidate.score.total;self.state.completed[count]=1;self.candidates[count]=Some(candidate);
            }
            if lower==2&&last==12{let candidates:Vec<_>=self.candidates[2..13].iter().map(|c|c.as_ref().expect("completed palette").clone()).collect();let (_,classification)=prepared.classify(pixels,&candidates)?;let mut minimum=lower;let mut minimum_score=self.state.scores[lower];for count in lower..25{if self.state.scores[count]<minimum_score{minimum=count;minimum_score=self.state.scores[count]}self.state.scores[count]=1.0}if classification.mode==2{self.state.scores[minimum]=0.75}else{self.state.scores[classification.color_count as usize]=0.0}}
        }self.finish_task(settings);Ok(())
    }
    pub fn classify(&mut self,input:&Value)->Result<TaskResult,String>{let settings=read_document_settings(input).map_err(|e|e.to_string())?;let extension=input["extension"].as_str().ok_or("Document classification requires an explicit extension string.")?;if self.state.original.width<2||self.state.original.height<2{return Err("Document classification needs dimensions of at least 2 by 2.".into())}let parameters=resolve_parameters(&json!({"stage":"classification"}))?;self.begin_task();self.apply_profile(&DocumentSettings{palette_mode:2,..settings.clone()},parameters);self.prepare_source(&settings)?;self.state.stage_keys.segmentation.clear();let source=self.state.source.clone();let image=ImageState{working:source.clone(),source};let analysis=analyze_prepared_image(&self.session,image,&self.state.parameters,extension,self.palette_controls())?;self.state.working=analysis.image.working.clone();self.state.parameters=analysis.parameters.clone();
        // Classification publishes candidate pixels before region segmentation.
        // Existing region metadata has a separate lifetime and must survive.
        let candidate=analysis.palette_analysis.candidates.last().unwrap();
        let (width,height)=(self.state.working.width,self.state.working.height);
        let map=self.state.segmentation.get_or_insert_with(||SegmentationSnapshot{width,height,indices:None,palette:Vec::new(),counts:Vec::new(),color_indices:Vec::new()});
        map.width=width;map.height=height;map.indices=Some(candidate.generated.indices.clone());map.palette=candidate.generated.palette.clone();
        let c=analysis.image_analysis.classification;let p=analysis.palette_analysis.classification;self.state.classification=DocumentClassification{category:c.image_type as i32,quality:c.quality as i32,palette_mode:p.mode as i32,color_count:p.color_count as i32};self.finish_cancellable_task(settings.clone());Ok(TaskResult{did_work:true,settings,state:self.snapshot(),analysis:Some(analysis)})
    }
    pub fn segment(&mut self,input:&Value,observer:Option<&mut DocumentObserver>)->Result<DocumentSnapshot,String>{let settings=read_document_settings(input).map_err(|e|e.to_string())?;self.segment_settings(settings,PaintSelection::Configured,input["paletteEncoding"].as_str(),observer)?;Ok(self.snapshot())}
    fn segment_settings(&mut self,settings:DocumentSettings,selection:PaintSelection,encoding:Option<&str>,mut observer:Option<&mut DocumentObserver>)->Result<(),String>{if matches!(settings.palette_mode,0|1)&&settings.palette.is_empty(){return Err("Fixed document segmentation needs at least one palette color.".into())}let retain_automatic_colors=selection!=PaintSelection::Configured || match encoding{Some("straight")=>false,Some("premultiplied")=>true,Some(_)=>return Err("Palette encoding must be straight or premultiplied.".into()),None=>self.automatic_palettes.iter().any(|(mode,palette)|*mode==settings.palette_mode&&*palette==settings.palette)};let parameters=Self::parameters(&settings,"segmentation")?;if parameters["Shared::is_anti_aliased"].as_f64()!=Some(0.0)&&(self.state.original.width<2||self.state.original.height<2){return Err("Anti-alias document segmentation needs dimensions of at least 2 by 2.".into())}self.begin_task();self.apply_profile(&settings,parameters);let key=document_segmentation_key(&settings);let work=!self.has_current_regions()||selection!=self.paint_selection||key!=self.state.stage_keys.segmentation||(encoding.is_some()&&retain_automatic_colors!=self.segmentation_palette_premultiplied);self.state.stage_keys.segmentation=key;
        if work {
            self.paint_selection = selection;
            self.segmentation_palette_premultiplied = retain_automatic_colors;
            self.automatic_premultiplied_colors = retain_automatic_colors;
            let jpeg_partition = match self.prepare_segmentation_source(&settings) {
                Ok(proposal) => proposal,
                Err(error) => {
                    self.state.stage_keys.segmentation.clear();
                    return self.interrupted(error);
                }
            };
            self.state.working = self.state.source.clone();
            let pixels = self.state.working.clone();
            // Observers have already received the settings. Keep the
            // proposed colors private to the segmentation stage.
            let recovered;
            let palette = match settings.palette_mode {
                0 | 1 => Some(settings.palette.as_slice()),
                2 => {
                    recovered = self.jpeg_plateau_palette();
                    recovered.as_deref()
                }
                _ => None,
            };
            let mut owner = SegmentationState::new(self.state.segmentation.as_ref(), pixels.width, pixels.height, palette);
            self.region_palette = None;
            if let Some(f) = self.state.fitting.as_mut() { f.complete = false; }
            let mut parameters = self.state.parameters.clone();
            // JPEG compression mixes inks even at a hard edge. Nearest-color
            // matching can turn the mix into a third ink.
            if selection == PaintSelection::JpegPlateaus && palette.is_some() {
                parameters["Shared::is_anti_aliased"] = json!(1);
            }
            let result=owner.run_with_paints(Raster{width:pixels.width,height:pixels.height,bgra:&pixels.bgra},&mut parameters,palette,selection,jpeg_partition.as_ref(),&mut|event,live,changed|{if changed {self.state.segmentation=Some(live.clone());}if let Some(minimum)=event.minimum_pixels{self.state.parameters["Segmenter::min_num_pixels"]=json!(minimum)}self.notify(DocumentProgress{stage:"segmentation",phase:event.phase,substep:event.substep,counter:event.counter,fraction:event.fraction,percent:event.percent,color_count:None,iteration:None},&mut observer)}).map(|_|());self.state.parameters=parameters;
            if let Err(error)=result{self.state.stage_keys.segmentation.clear();self.state.stage_keys.segmentation_edits.clear();self.state.stage_keys.smoothing.clear();self.state.stage_keys.fitting.clear();return self.interrupted(error)}
            let segmented=owner.into_snapshot();self.region_palette=Some(segmented.palette.clone());self.state.segmentation=Some(segmented);self.region_identity=self.region_identity.wrapping_add(1);self.editor=None;self.committed_editing=None;self.state.contours=None;self.state.smoothing=None;self.state.fitting=None;self.state.stage_keys.segmentation_edits.clear();self.state.stage_keys.smoothing.clear();self.state.stage_keys.fitting.clear();
        }self.finish_task(settings);Ok(())
    }
    fn interrupted(&mut self,error:String)->Result<(),String>{if error!=CANCEL_TASK{return Err(error)}self.cancel.store(true,Ordering::Relaxed);self.state.status=2;self.state.progress=100;Ok(())}
    fn bind_smoothing(&mut self)->Result<(),String>{let geometry=self.state.contours.as_ref().ok_or("Document fitting needs completed contours.")?;match self.fitter.as_mut(){None=>self.fitter=Some(ContourFitter::new(geometry)?),Some(f) if self.fitter_identity==self.region_identity=>f.set_contours(geometry)?,Some(f)=>f.set_regions(geometry)?}self.fitter_identity=self.region_identity;Ok(())}
    fn uses_coarse_source_fit(&self, settings: &DocumentSettings, smoothing: &Value) -> bool {
        !settings.advanced && self.state.stage_keys.segmentation_edits.is_empty()
            && (1..3).any(|phase| smoothing["ContourSmoother::is_enabled"][phase].as_f64() == Some(1.))
    }

    pub fn smooth(&mut self,input:&Value,observer:Option<&mut DocumentObserver>)->Result<DocumentSnapshot,String>{let settings=read_document_settings(input).map_err(|e|e.to_string())?;self.smooth_settings(settings,observer)?;Ok(self.snapshot())}
    fn smooth_settings(&mut self,settings:DocumentSettings,mut observer:Option<&mut DocumentObserver>)->Result<(),String>{if self.region_palette.is_none(){return Err("Document smoothing needs completed segmentation.".into())}let mut parameters=Self::parameters(&settings,"smoothing")?;
        // After detecting corners, increasing the smoothing force rounds off
        // the short edges between them. Fit the corner pass directly instead.
        let strengths=&parameters["ContourSmoother::prior_strengths"];
        let stop_after_corners=!settings.advanced && parameters["ContourSmoother::do_puncture_corners"][1].as_f64()==Some(1.0)
            && strengths[2].as_f64()>strengths[1].as_f64();
        if stop_after_corners { parameters["ContourSmoother::is_enabled"][2]=json!(0); }
        let replace_later_phases = self.uses_coarse_source_fit(&settings, &parameters);
        self.begin_task();self.apply_profile(&settings,parameters);let key=document_smoothing_key(&settings,&self.state.stage_keys.segmentation_edits);let work=key!=self.state.stage_keys.smoothing;self.state.stage_keys.smoothing=key;
        if work{
            let map=self.state.segmentation.as_ref().unwrap();
            let indices:Vec<i64>=map.indices.as_ref().ok_or("Document smoothing needs produced labels.")?.iter().map(|v|*v as i64).collect();
            let counts:Vec<i64>=map.counts.iter().map(|v|*v as i64).collect();
            let color_indices:Vec<i64>=map.color_indices.iter().map(|v|*v as i64).collect();
            let palette:Vec<f64>=self.region_palette.as_ref().unwrap().iter().map(|v|*v as f64).collect();
            let geometry=extract_contours(&ContourInput{width:map.width as f64,height:map.height as f64,indices:&indices,counts:&counts,color_indices:&color_indices,palette:&palette,anti_alias:Some(self.state.parameters["Shared::is_anti_aliased"].as_f64()!=Some(0.0))}).map_err(|e|e.to_string())?;
            // Region IDs own creation slots even after controls reload a shorter
            // live palette. Overlay that palette's entire prefix before handing
            // the complete, stage-owned table to the sampler. Output colors still
            // come from the unchanged creation palette in the contour geometry.
            let mut sampling_palette=palette;
            sampling_palette.resize(sampling_palette.len().max(map.palette.len()),0.0);
            for (slot,&color) in sampling_palette.iter_mut().zip(&map.palette){*slot=color as f64;}
            let pixels=self.state.working.clone();let mut parameters=self.state.parameters.clone();self.state.fitting=None;
            // The recorded budgets (30 and 200 steps) belong to a solver that often stalled.
            // Automatic mode has one gentle pass: after about 100 steps tips and corners are
            // sharp, and more steps only cost time and pull thin strokes off their place. The
            // passes of manual mode and edited drawings pull harder, and near their low point
            // round stroke ends turn square. Ten steps each keep them round.
            let untouched=!settings.advanced && self.state.stage_keys.segmentation_edits.is_empty();
            let steps=if untouched {100} else {10};
            for phase in 0..3 {parameters[format!("ContourSmoother::phase_{phase}.cg_max_iter")]=json!(steps);}
            let session=self.session.clone();
            let mut checkpointed = false;
            let result=smooth_with_corner_policy(&SmoothContourInput{width:pixels.width as i64,height:pixels.height as i64,bgra:&pixels.bgra,geometry:&geometry,indices:&indices,palette:&sampling_palette,parameters:&parameters},&mut||session.next_random(),stop_after_corners,replace_later_phases,Some(&mut |event, live| {
                // Keep the last checkpoint on engine errors as well as cancellation.
                // Coordinates and penalties change each iteration. Region boundaries
                // can change during corner puncture between phases.
                if let Some(previous) = self.state.smoothing.as_mut().filter(|_| checkpointed) {
                    previous.geometry.nodes.clone_from(&live.geometry.nodes);
                    if previous.geometry.regions != live.geometry.regions {
                        previous.geometry.regions.clone_from(&live.geometry.regions);
                    }
                    previous.penalty_counts.copy_from_slice(live.penalty_counts);
                } else {
                    self.state.smoothing = Some(SmoothedContours {
                        geometry: live.geometry.clone(),
                        penalty_counts: live.penalty_counts.to_vec(),
                        border_counts: live.border_counts,
                        reference_positions: live.reference_positions.to_vec(),
                    });
                    checkpointed = true;
                }
                if observer.is_some() { self.state.contours = Some(live.geometry.clone()); }
                self.notify(DocumentProgress {
                    stage: "smoothing", phase: event.phase, substep: event.substep, counter: event.counter,
                    fraction: event.fraction, percent: event.percent, color_count: None, iteration: None,
                }, &mut observer)
            }));
            if result.is_err() && checkpointed && observer.is_none() {
                self.state.contours = self.state.smoothing.as_ref().map(|snapshot| snapshot.geometry.clone());
            }
            match result{Ok(smoothed)=>{self.state.contours=Some(smoothed.geometry.clone());self.state.smoothing=Some(smoothed)},Err(e)=>{self.state.stage_keys.smoothing.clear();self.state.stage_keys.fitting.clear();if self.state.contours.is_some(){self.bind_smoothing()?}return self.interrupted(e)}}self.state.fitting=None;self.state.stage_keys.fitting.clear();self.bind_smoothing()?;
        }
        if !self.finish_cancellable_task(settings){self.state.stage_keys.smoothing.clear();self.state.stage_keys.fitting.clear()}
        Ok(())
    }
    fn sync_fitting(&mut self,snapshot:FitterSnapshot){if let Some(contours)=self.state.contours.as_mut(){for (n,f) in contours.nodes.iter_mut().zip(&snapshot.nodes){n.kind=f.kind}}let chains=self.state.fitting.as_mut().and_then(|f|f.output_chains.take());self.state.fitting=Some(DocumentFitting{complete:false,geometry:FittedGeometry { layers: None, cubic_storage_slots:snapshot.cubic_storage_slots,cubics:snapshot.cubics,nodes:snapshot.nodes,regions:snapshot.regions},cubic_availability:snapshot.cubic_availability,output_chains:chains,paints:Default::default()})}
    pub fn fit(&mut self,input:&Value,observer:Option<&mut DocumentObserver>)->Result<DocumentSnapshot,String>{let settings=read_document_settings(input).map_err(|e|e.to_string())?;self.fit_settings(settings,observer)?;Ok(self.snapshot())}
    fn fit_settings(&mut self,settings:DocumentSettings,mut observer:Option<&mut DocumentObserver>)->Result<(),String>{if self.state.contours.is_none(){return Err("Document fitting needs completed contours.".into())}let parameters=Self::parameters(&settings,"fitting")?;self.begin_task();self.apply_profile(&settings,parameters);let key=document_fitting_key(&settings,&self.state.stage_keys.segmentation_edits);let work=key!=self.state.stage_keys.fitting;self.state.stage_keys.fitting=key;
        if work{
            let mut fitter=self.fitter.take().ok_or("Document fitting needs completed contours.")?;let parameters=FittingParameters::from_json(&self.state.parameters);let result=fitter.run(&parameters,Some(&mut|event,live:&ContourFitter|{if observer.is_some(){self.sync_fitting(live.snapshot())}self.notify(DocumentProgress{stage:"fitting",phase:event.phase,substep:event.substep,counter:event.counter,fraction:event.fraction,percent:event.percent,color_count:None,iteration:None},&mut observer)}));let result=result.and_then(|mut geometry|{
            let automatic_unedited = !settings.advanced && self.state.stage_keys.segmentation_edits.is_empty();
            // Sampling the raw blocks again would paint the compression
            // artifacts back onto the recovered outlines.
            let recovered = self.recovered_mean_variance.map(|_| &self.state.source);
            use crate::curve_coverage::{JpegFit, SourceHints};
            let evidence = self.jpeg_quantization.as_ref().and_then(|q| q.shading.as_ref());
            let jpeg = if self.paint_selection == PaintSelection::JpegPlateaus {
                Some(JpegFit::Flat(evidence))
            } else {
                recovered.and(evidence).map(JpegFit::Shaded)
            };
            let paint_input = recovered.unwrap_or(&self.state.original);
            let fit_paints = automatic_unedited && (settings.palette_mode == 2 || self.segmentation_palette_premultiplied);
            let mut interiors = None;
            let fit_interiors = |g: &FittedGeometry, labels: &[i32]| {
                crate::region_gradient::fit(paint_input, labels, g, recovered.is_some())
            };
            if automatic_unedited {
                let colors=geometry.regions.iter().map(|r|presentation_color(r.bgra,self.automatic_premultiplied_colors)).collect::<Vec<_>>();
                let reference=self.state.smoothing.as_ref().map_or(&[][..],|s|s.reference_positions.as_slice());
                let coarse = self.uses_coarse_source_fit(&settings, &Self::parameters(&settings, "smoothing")?);
                let labels = self.state.segmentation.as_ref().and_then(|s| s.indices.as_deref())
                    .ok_or("Source curve fitting needs completed segmentation.")?;
                let paints = if (coarse || recovered.is_some()) && fit_paints {
                    let mut paints = fit_interiors(&geometry, labels);
                    // This fit uses only the labels and region colors. An opaque JPEG
                    // keeps both through curve fitting and coverage calibration.
                    if recovered.is_some() && geometry.regions.iter().all(|r| r.bgra[3] == 255) {
                        interiors = Some(paints.clone());
                    }
                    // That fit needs an enclosed interior. A thin outline has none, and with one
                    // flat color the curves would change its width wherever its shade changes.
                    let areas = crate::curve_coverage::material_areas(&geometry, self.state.source.width, self.state.source.height);
                    crate::region_gradient::fit_materials(
                        &self.state.source, &areas, &colors, &mut paints, true, jpeg,
                    );
                    paints
                } else { Default::default() };
                let hints = SourceHints { labels: coarse.then_some(labels), jpeg };
                crate::curve_coverage::refine(&mut geometry, &self.state.source, &colors, &paints, reference,
                    hints, &self.cancel).ok_or_else(|| CANCEL_TASK.to_string())?;
            }
            let mut surface = None;
            let paints=if fit_paints {
                let labels=self.state.segmentation.as_ref().and_then(|s|s.indices.as_deref()).ok_or("Paint fitting needs completed segmentation.")?;
                let areas=crate::curve_coverage::material_areas(&geometry,self.state.source.width,self.state.source.height);
                if self.paint_selection==PaintSelection::Local {
                    crate::region_gradient::calibrate_coverage(&self.state.source,&mut geometry,&areas);
                }
                let mut paints = interiors.unwrap_or_else(|| fit_interiors(&geometry, labels));
                let colors=geometry.regions.iter().map(|r|presentation_color(r.bgra,self.automatic_premultiplied_colors)).collect::<Vec<_>>();
                let partition = crate::region_gradient::fit_materials(
                    &self.state.source, &areas, &colors, &mut paints, false, jpeg,
                );
                if self.paint_selection == PaintSelection::Local {
                    // Judge both reconstructions on the same input. A denoiser can erase
                    // a narrow mark or turn a set of hatch marks into a smooth ramp.
                    let source = recovered.map(std::borrow::Cow::Borrowed)
                        .unwrap_or_else(|| self.unfiltered_source(&settings));
                    let error = crate::region_gradient::drawing_error(&source, partition);
                    surface = crate::paint_layers::fit_surface(&source, error, self.recovered_mean_variance.unwrap_or(0.), &self.cancel);
                }
                paints
            }else{Default::default()};
            crate::curve_coverage::quantize_coordinates(&mut geometry,&self.cancel).ok_or_else(||CANCEL_TASK.to_string())?;
            Ok((geometry, paints, surface))
        });match result{Ok((mut geometry, paints, surface))=>{if let Some(contours)=self.state.contours.as_mut(){for (n,f) in contours.nodes.iter_mut().zip(&geometry.nodes){n.kind=f.kind}}
            geometry.layers = self.state.segmentation.as_ref().and_then(|s| s.indices.as_deref())
                .map(|labels| crate::paint_layers::LayerPlan {
                    stack: crate::paint_layers::plan(&self.state.source, labels, &geometry),
                    surface,
                });
            let output_chains=Some(assemble_output_shapes(&geometry));self.background.accept_vectors(geometry.regions.len());
            let mut cubic_availability = fitter.cubic_availability();
            cubic_availability.resize(geometry.cubic_storage_slots, 1);
            self.state.fitting=Some(DocumentFitting{complete:true,geometry,cubic_availability,output_chains,paints});self.fitter=Some(fitter)},Err(error)=>{self.sync_fitting(fitter.snapshot());self.fitter=Some(fitter);self.state.stage_keys.fitting.clear();return self.interrupted(error)}}
        }
        if !self.finish_cancellable_task(settings){self.state.stage_keys.fitting.clear()}
        Ok(())
    }
    pub fn run_task(&mut self,stage:&str,input:&Value,observer:Option<&mut DocumentObserver>)->Result<TaskResult,String>{self.run_task_with_paints(stage,input,PaintSelection::Configured,observer)}
    fn run_task_with_paints(&mut self,stage:&str,input:&Value,selection:PaintSelection,observer:Option<&mut DocumentObserver>)->Result<TaskResult,String>{if stage=="classification"{return self.classify(input)}let settings=read_document_settings(input).map_err(|e|e.to_string())?;let mut work=self.key(stage,&settings)?!=self.current_key(stage);if stage=="segmentation"{work|=!self.has_current_regions()||selection!=self.paint_selection;match input["paletteEncoding"].as_str(){Some("straight")=>work|=self.segmentation_palette_premultiplied,Some("premultiplied")=>work|=!self.segmentation_palette_premultiplied,Some(_)=>return Err("Palette encoding must be straight or premultiplied.".into()),None=>{}}}let range=if stage=="palette"{Some(Self::palette_range(input)?)}else{None};if let Some((lower,last))=range{work|=(lower..=last).any(|n|self.state.completed[n]==0)}if !work{if stage=="palette"{self.state.settings=settings.clone();self.save_editing_checkpoint()}}else{match stage{"palette"=>{let (lower,last)=range.unwrap();self.analyze_settings(settings.clone(),lower,last,observer)?},"segmentation"=>self.segment_settings(settings.clone(),selection,input["paletteEncoding"].as_str(),observer)?,"smoothing"=>self.smooth_settings(settings.clone(),observer)?,_=>self.fit_settings(settings.clone(),observer)?}}Ok(TaskResult{did_work:work,settings,state:self.snapshot(),analysis:None})}
    pub fn source_alpha_type(&mut self)->u8{*self.source_alpha_type.get_or_insert_with(||{let mut kind=0;for p in self.state.original.bgra.chunks_exact(4){if p[3]>0&&p[3]<255{return 2}if p[3]==0{kind=1}}kind})}
    pub fn run_export(&mut self,save:impl FnOnce(&mut dyn FnMut(i32)->Result<(),String>)->Result<u32,String>)->Result<DocumentSnapshot,String>{
        if !self.state.fitting.as_ref().is_some_and(|f|f.complete){return Err("Document export needs completed fitted geometry.".into())}
        self.begin_task();
        let result=save(&mut|percent|{self.state.progress=percent;if self.cancel.load(Ordering::Relaxed){Err(CANCEL_TASK.into())}else{Ok(())}});
        self.state.status=observer_result(&self.cancel,result)?;
        Ok(self.snapshot())
    }
    /// Application save path borrowing fitted storage instead of snapshotting it.
    /// The saver retains native open/flush/interruption status and file lifetime.
    pub fn save_vector_file(&mut self,path:&std::path::Path,options:&crate::export_options::ExportOptions,on_progress:Option<&mut dyn FnMut(i32)->Result<(),String>>)->Result<crate::vector_file::VectorFileResult,String>{
        self.save_vector_file_with_environment(path,options,&DocumentExportEnvironment::default(),on_progress)
    }
    pub fn export_svg(&self, options:&crate::export_options::ExportOptions)->Result<String,String>{
        self.with_vector_paints(options, |vector,paints| crate::vector_file::collect_text(|output| crate::document_svg::serialize_painted(vector,paints,output)))
    }
    pub fn export_pdf(&self, options:&crate::export_options::ExportOptions)->Result<Vec<u8>,String>{
        self.with_vector_paints(options, crate::pdf::export_painted)
    }
    fn with_vector_paints<T>(&self, options:&crate::export_options::ExportOptions, render:impl FnOnce(&crate::vector_output::VectorOutputInput<'_>,Option<&crate::region_gradient::RegionPaints>)->Result<T,crate::vector_output::VectorOutputError>)->Result<T,String>{
        let geometry=self.presentation_geometry().ok_or("Document export needs completed fitted geometry.")?;
        let hidden:Vec<_>=self.background.snapshot().hidden_regions.iter().map(|&r|r as i64).collect();
        let mut vector=crate::vector_output::VectorOutputInput::new(&geometry,self.state.original.width as i64,self.state.original.height as i64);
        vector.layout=options.layout;vector.thin_stroke=options.thin_stroke;vector.hidden_regions=&hidden;
        render(&vector,self.state.fitting.as_ref().map(|f|&f.paints)).map_err(|e|e.to_string())
    }
    pub fn save_vector_file_with_environment(&mut self,path:&std::path::Path,options:&crate::export_options::ExportOptions,environment:&DocumentExportEnvironment,on_progress:Option<&mut dyn FnMut(i32)->Result<(),String>>)->Result<crate::vector_file::VectorFileResult,String>{
        self.save_vector_file_admitted(path,options,environment,true,on_progress)
    }
    pub fn save_vector_file_admitted(&mut self,path:&std::path::Path,options:&crate::export_options::ExportOptions,environment:&DocumentExportEnvironment,overwrite:bool,on_progress:Option<&mut dyn FnMut(i32)->Result<(),String>>)->Result<crate::vector_file::VectorFileResult,String>{
        self.save_vector_file_impl(path,options,environment,overwrite,false,on_progress)
    }
    pub fn save_vector_file_safely(&mut self,path:&std::path::Path,options:&crate::export_options::ExportOptions,on_progress:Option<&mut dyn FnMut(i32)->Result<(),String>>)->Result<crate::vector_file::VectorFileResult,String>{
        self.save_vector_file_impl(path,options,&DocumentExportEnvironment::default(),false,true,on_progress)
    }
    fn save_vector_file_impl(&mut self,path:&std::path::Path,options:&crate::export_options::ExportOptions,environment:&DocumentExportEnvironment,overwrite:bool,safe:bool,mut on_progress:Option<&mut dyn FnMut(i32)->Result<(),String>>)->Result<crate::vector_file::VectorFileResult,String>{
        if !self.state.fitting.as_ref().is_some_and(|f|f.complete){return Err("Document export needs completed fitted geometry.".into())}
        self.begin_task();
        let hidden:Vec<i64>=self.background.snapshot().hidden_regions.iter().map(|v|*v as i64).collect();
        let geometry=self.presentation_geometry().ok_or("Document export needs completed fitted geometry.")?.into_owned();
        let vector=crate::vector_output::VectorOutputInput{geometry:&geometry,width:self.state.source.width as i64,height:self.state.source.height as i64,output_size:environment.output_size,layout:options.layout,thin_stroke:options.thin_stroke,hidden_regions:&hidden};
        let mut input=crate::vector_file::VectorFileInput::new(vector);
        input.paints=self.state.fitting.as_ref().map(|f|&f.paints);
        input.eps.compact=options.compact;
        input.eps.creation_date=environment.creation_date.clone();
        input.reference_device=environment.reference_device;
        if input.reference_device.is_none()&&path.as_os_str().as_encoded_bytes().ends_with(b".emf"){
            input.reference_device=Some(crate::emf::EmfDevice::current_display().map_err(|e|e.to_string())?);
        }
        let palette=self.presentation_palette(&geometry);
        input.palette=&palette;
        input.dxf_curve_mode=match options.curve_mode{crate::export_options::CurveMode::Splines=>crate::dxf::DxfCurveMode::Splines,crate::export_options::CurveMode::SparseLines=>crate::dxf::DxfCurveMode::SparseLines,crate::export_options::CurveMode::DenseLines=>crate::dxf::DxfCurveMode::DenseLines};
        let progress=&mut self.state.progress;let cancel=&self.cancel;
        let mut observer=|percent|{
            *progress=percent;
            if let Some(cb)=on_progress.as_deref_mut(){observer_result(cancel,cb(percent)).map_err(crate::vector_output::VectorOutputError)?}
            if cancel.load(Ordering::Relaxed){return Err(crate::vector_output::VectorOutputError(CANCEL_TASK.into()))}
            Ok(())
        };
        let format=crate::vector_file::Format::from_document_path(path);
        let result=if safe { crate::vector_file::write_safely(format,path,&input,&mut observer) } else { crate::vector_file::write_admitted(format,path,&input,overwrite,&mut observer) }.map_err(|e|e.to_string())?;
        self.state.status=result.status as u32;Ok(result)
    }
    fn merged_settings(&self,input:&Value)->Result<DocumentSettings,String>{let mut s=self.state.settings.to_json();let values=input.as_object().ok_or("Automatic processing requires controls with an extension.")?;for(k,v)in values{s.insert(k.clone(),v.clone());}read_document_settings(&Value::Object(s)).map_err(|e|e.to_string())}
    fn batch_settings(&self,controls:&BatchControls)->Result<DocumentSettings,String>{let mut s=self.state.settings.to_json();for (k,v) in &controls.overrides{s.insert(k.clone(),v.clone());}for(k,v)in [("advanced",json!(controls.advanced)),("category",json!(controls.category)),("quality",json!(controls.quality)),("paletteMode",json!(controls.palette_mode)),("backgroundMode",json!(controls.background_mode)),("palette",json!(controls.palette)),("background",json!([1,1,1,1]))]{s.insert(k.into(),v);}read_document_settings(&Value::Object(s)).map_err(|e|e.to_string())}
    fn selected_palette(&self,count:usize)->Vec<f32>{self.state.palettes[count].chunks_exact(4).flat_map(|c|c.iter().rev().map(|v|(((*v as f64*65535.0+0.5).floor())/65535.0) as f32)).collect()}
    /// Palette analysis publishes tentative labels before each progress callback.
    /// Even an interrupted analysis can replace the editor's last region map.
    /// Drop the committed regions, but keep the segmentation stage key: native
    /// analysis leaves it unchanged.
    pub fn analyze_palette_for_output(&mut self, input: &Value, mut observer: Option<&mut DocumentObserver>) -> Result<TaskResult, String> {
        let mut published = false;
        let result = self.run_task("palette", input, Some(&mut |progress, state| {
            published = true;
            observer.as_deref_mut().map_or(Ok(()), |notify| notify(progress, state))
        }));
        if published { self.region_palette = None; }
        result
    }
    /// Palette analysis publishes intermediate region labels. A preview must keep
    /// those labels out of the active segmentation and its undo history.
    pub fn preview_palette(&mut self, input: &Value, count: usize) -> Result<Vec<f32>, String> {
        if !(2..=24).contains(&count) { return Err("Choose 2 to 24 colors.".into()); }
        let settings = read_document_settings(input).map_err(|e| e.to_string())?;
        let mode = settings.palette_mode;
        let palette = if self.state.completed[count] != 0 && document_palette_key(&settings) == self.state.stage_keys.palette {
            self.selected_palette(count)
        } else {
            let mut preview = self.session.create_document();
            preview.install_source(self.state.original.clone(), self.shadow_control.ok_or("Open an image first.")?);
            preview.analyze_settings(settings, count, count, None)?;
            preview.selected_palette(count)
        };
        self.remember_generated_palette(mode, &palette);
        Ok(palette)
    }
    fn minimum_palette(&self)->Option<usize>{let mut minimum=1e10;let mut selected=None;for count in 0..25{if self.state.completed[count]!=0&&(self.state.scores[count] as f64)<minimum{minimum=self.state.scores[count] as f64;selected=Some(count)}}selected}
    fn apply_selected_palette(&self, selection: &mut AutomaticSelection, count: usize, automatic: bool) {
        let mut palette = self.selected_palette(count);
        if automatic && let Some(exact) = exact_palette_replacement(&self.palette_raster, &palette) {
            palette = exact;
        } else if automatic && let Some(ink) = missing_visible_ink(&self.palette_raster, &palette,
            self.state.parameters["PaletteFinder::cost_per_color"].as_f64().expect("palette stage sets color cost")) {
            let paint = ink.map(|byte| f32::from(byte) / 255.);
            let (colors, _) = palette.as_chunks::<4>();
            let duplicate = colors.iter().enumerate().position(|(i, c)| colors[..i].contains(c));
            if let Some(i) = duplicate {
                palette[4*i..4*i+4].copy_from_slice(&paint);
            } else {
                palette.extend(paint);
                selection.settings.palette_mode = 1;
            }
        }
        if automatic && matches!(selection.settings.palette_mode, 0 | 1) && fixed_palette_misses_shading(&self.palette_raster, &palette) {
            selection.settings.palette_mode = 2;
            selection.settings.palette.clear();
        } else {
            selection.palette_count = Some(palette.len() / 4);
            selection.settings.palette = palette;
        }
    }
    fn promote_automatic_two_color_palette(&self, settings: &mut DocumentSettings) -> Option<usize> {
        if settings.palette_mode != 0 {
            return None;
        }
        // Public scores encode the classifier's decision. The candidates retain
        // their measured reconstruction error and the penalty for adding colors.
        let mut best = self.candidates[2].as_ref()?;
        for candidate in self.candidates[3..=12].iter().flatten() {
            if candidate.score.total < best.score.total {
                best = candidate;
            }
        }
        if best.color_count > 2 {
            settings.palette_mode = 1;
            Some(best.color_count)
        } else {
            None
        }
    }
    pub fn run_automatic(&mut self,input:&Value)->Result<AutomaticResult,String>{self.run_automatic_with_observers(input,None,None)}
    pub fn run_automatic_with_observer(&mut self,input:&Value,observer:Option<&mut DocumentObserver>)->Result<AutomaticResult,String>{self.run_automatic_with_observers(input,observer,None)}
    pub fn run_automatic_with_observers(&mut self,input:&Value,mut observer:Option<&mut DocumentObserver>,mut on_stage:Option<&mut DocumentStageObserver>)->Result<AutomaticResult,String>{
        let extension=input["extension"].as_str().ok_or("Automatic processing requires an extension string.")?;let mut settings=self.merged_settings(input)?;settings.advanced=false;let alpha=self.source_alpha_type();let mut classify=Value::Object(settings.to_json());classify["extension"]=json!(extension);let result=self.run_task("classification",&classify,None)?;if result.state.status==2{return Err(CANCEL_TASK.into())}let c=&result.state.classification;settings.category=c.category;settings.quality=c.quality;settings.palette_mode=c.palette_mode;settings.preserve_source_transparency();let mut selection=AutomaticSelection{settings,palette_count:None,recommended_background_mode:0};if let Some(cb)=on_stage.as_deref_mut(){cb("classification",&result,&selection)?}
        if matches!(selection.settings.palette_mode,0|1){let mut controls=Value::Object(selection.settings.to_json());controls["lower"]=json!(2);controls["upper"]=json!(12);let result=self.run_task("palette",&controls,observer.as_mut().map(|o|&mut **o as &mut DocumentObserver))?;let count = self.promote_automatic_two_color_palette(&mut selection.settings)
                .or_else(|| self.minimum_palette())
                .ok_or("Automatic palette selection found no eligible candidate.")?;
            self.apply_selected_palette(&mut selection, count, true);if let Some(cb)=on_stage.as_deref_mut(){cb("palette",&result,&selection)?}}
        // Keep the selected palette provenance even if segmentation is interrupted.
        // Current fitted geometry retains its own encoding until segmentation replaces it.
        self.remember_generated_palette(selection.settings.palette_mode,&selection.settings.palette);
        self.run_paint_stages(&selection,true,observer,on_stage)?;
        Ok(AutomaticResult{settings:selection.settings,palette_count:selection.palette_count,source_alpha_type:alpha,recommended_background_mode:selection.recommended_background_mode,state:self.snapshot()})
    }
    fn jpeg_plateau_palette(&self) -> Option<Vec<f32>> {
        if self.paint_selection != PaintSelection::JpegPlateaus { return None; }
        let jpeg = self.jpeg_quantization.as_ref()?;
        let evidence = jpeg.flat.as_ref()?;
        let image = &self.state.original;
        let inks = evidence.plateau_palette(image.width, &image.bgra)?;
        if !evidence.covers_levels(image.width, &image.bgra, &inks, jpeg.shading.as_ref()) { return None; }
        let palette: Vec<_> = inks.iter().flatten().map(|&x| f32::from(x) / 255.).collect();
        (!fixed_palette_misses_shading(image, &palette)).then_some(palette)
    }
    /// Discard at most one segmentation. Only the chosen labels reach
    /// smoothing, which consumes the session random stream, and fitting.
    fn run_paint_stages(
        &mut self,
        selection: &AutomaticSelection,
        automatic: bool,
        mut observer: Option<&mut DocumentObserver>,
        mut on_stage: Option<&mut DocumentStageObserver>,
    ) -> Result<(), String> {
        let settings = Value::Object(selection.settings.to_json());
        let jpeg = self.jpeg_quantization.clone();
        let shading = jpeg.as_ref().and_then(|q| q.shading.as_ref());
        let trial = jpeg.as_ref().and_then(|q| q.flat.as_ref()).filter(|evidence| {
            let image = &self.state.original;
            // Batch analysis can leave a suggested palette even when
            // segmentation uses unrestricted colors.
            automatic && (selection.settings.palette_mode == 2 ||
                evidence.covers_levels(image.width, &image.bgra, &palette_bytes(&selection.settings.palette), shading))
        });
        let mut paints = match (automatic, trial) {
            (true, None) => PaintSelection::Local,
            (true, Some(_)) => PaintSelection::JpegPlateaus,
            _ => PaintSelection::Configured,
        };
        for stage in ["segmentation", "smoothing", "fitting"] {
            let mut task = self.run_task_with_paints(stage, &settings, paints, observer.as_deref_mut())?;
            if task.did_work && task.state.status == 2 { return Err(CANCEL_TASK.into()); }
            if stage == "segmentation" && automatic {
                if let Some(evidence) = trial {
                    let image = &self.state.original;
                    let map = self.state.segmentation.as_ref().ok_or("Missing JPEG segmentation.")?;
                    let labels = map.indices.as_deref().ok_or("Missing JPEG labels.")?;
                    let palette = palette_bytes(&map.palette);
                    let accepted = evidence.explains(image.width, image.height, &image.bgra, |i| {
                        palette[map.color_indices[labels[i] as usize] as usize]
                    }, &self.cancel);
                    if self.cancel.load(Ordering::Relaxed) { return Err(CANCEL_TASK.into()); }
                    if !accepted {
                        drop(task);
                        paints = PaintSelection::Local;
                        task = self.run_task_with_paints(stage, &settings, paints, observer.as_deref_mut())?;
                        if task.state.status == 2 { return Err(CANCEL_TASK.into()); }
                    }
                }
                self.automatic_premultiplied_colors = self.state.stage_keys.segmentation_edits.is_empty();
            }
            if let Some(cb) = on_stage.as_deref_mut() { cb(stage, &task, selection)?; }
        }
        Ok(())
    }
    pub fn run_batch_image(&mut self,input:&Value)->Result<AutomaticResult,String>{self.run_batch_image_with_observers(input,None,None)}
    pub fn run_batch_image_with_observers(&mut self,input:&Value,mut observer:Option<&mut DocumentObserver>,mut on_stage:Option<&mut DocumentStageObserver>)->Result<AutomaticResult,String>{
        let requested=read_batch_controls(input).map_err(|e|e.to_string())?;let extension=input["extension"].as_str().ok_or("Batch image processing requires an extension string.")?;let mut settings=self.batch_settings(&requested)?;let alpha=self.source_alpha_type();let classify=!requested.advanced&&[requested.category,requested.quality,requested.palette_mode].contains(&3);
        if classify{let mut controls=Value::Object(settings.to_json());controls["extension"]=json!(extension);let result=self.run_task("classification",&controls,None)?;if result.state.status==2{return Err(CANCEL_TASK.into())}if let Some(cb)=on_stage.as_deref_mut(){cb("classification",&result,&AutomaticSelection{settings:settings.clone(),palette_count:None,recommended_background_mode:0})?}}
        let c = &self.state.classification;
        if classify {
            if requested.category == 3 { settings.category = c.category; }
            if requested.quality == 3 { settings.quality = c.quality; }
            if requested.palette_mode == 3 { settings.palette_mode = c.palette_mode; }
        }
        if !requested.advanced && requested.background_mode == 3 {
            settings.preserve_source_transparency();
        }
        let mut selection=AutomaticSelection{settings,palette_count:None,recommended_background_mode:0};
        let automatic_palette = !requested.advanced && requested.palette_mode == 3 && requested.color_count == 0;
        if if requested.advanced{requested.palette_mode==1}else{requested.palette_mode!=2}{let mut controls=Value::Object(selection.settings.to_json());controls["lower"]=json!(if requested.advanced{requested.color_count}else{2});controls["upper"]=json!(if requested.advanced{requested.color_count}else{12});let result=self.run_task("palette",&controls,observer.as_mut().map(|o|&mut **o as &mut DocumentObserver))?;if let Some(cb)=on_stage.as_deref_mut(){cb("palette",&result,&selection)?}let count=if requested.advanced{Some(requested.color_count as usize)}else if selection.settings.palette_mode == 0 {
            if automatic_palette
                && let Some(count) = self.promote_automatic_two_color_palette(&mut selection.settings)
            {
                Some(count)
            } else {
                Some(2)
            }
        } else if requested.palette_mode==1&&requested.color_count!=0{Some(requested.color_count as usize)}else{self.minimum_palette()}.ok_or("Batch palette selection found no eligible candidate.")?;self.apply_selected_palette(&mut selection, count, automatic_palette);self.remember_generated_palette(selection.settings.palette_mode,&selection.settings.palette)}
        self.run_paint_stages(&selection,automatic_palette,observer,on_stage)?;
        Ok(AutomaticResult{settings:selection.settings,palette_count:selection.palette_count,source_alpha_type:alpha,recommended_background_mode:selection.recommended_background_mode,state:self.snapshot()})
    }
    pub fn begin_editing(&mut self)->Result<EditorSnapshot,String>{
        let map=self.state.segmentation.as_ref().ok_or("Document editing needs completed segmentation.")?;let palette=self.region_palette.as_ref().ok_or("Document editing needs completed segmentation.")?;self.background.finish();
        if self.editor.is_none(){let indices=map.indices.as_ref().ok_or("Document editing needs completed segmentation.")?;let mut bgra=vec![0;map.width*map.height*4];for(pixel,&index)in indices.iter().enumerate(){let color=map.color_indices[index as usize] as usize;for c in 0..4{bgra[pixel*4+c]=(palette[color*4+c] as f64*255.0+0.5).floor() as u8}}let background=self.state.settings.background.map(|v|v as f64);let color:Vec<f64>=palette[..4].iter().map(|v|*v as f64).collect();self.editor=Some(SegmentationEditor::new(map.width as i64,map.height as i64,&bgra,&self.state.original.bgra,&background,&color,self.state.settings.background_mode)?)}Ok(self.editor.as_ref().unwrap().snapshot())
    }
    /// Product-facing editing uses straight colors for a fresh automatic trace.
    /// The original begin_editing method remains available for reference replay.
    pub fn begin_editing_for_output(&mut self)->Result<EditorSnapshot,String>{
        self.begin_editing()?;
        if self.automatic_premultiplied_colors{
            self.editor.as_mut().unwrap().enable_straight_colors()?;
        }
        Ok(self.editor.as_ref().unwrap().snapshot())
    }
    fn editing_session(&mut self)->Result<&mut SegmentationEditor,String>{self.editor.as_mut().ok_or_else(||"Call beginEditing before editing the document.".into())}
    pub fn edit(&mut self,command:&Value)->Result<EditorSnapshot,String>{self.editing_session()?.apply(command)}
    pub fn editing_state(&self)->Option<EditorSnapshot>{self.editor.as_ref().map(|e|e.snapshot())}
    pub fn editing_history(&self)->(usize,usize){self.editor.as_ref().map_or((0,0),|e|e.history_state())}
    pub fn leave_editing(&mut self)->Result<(),String>{self.editing_session()?.end_editing();Ok(())}
    pub fn restore_committed_editing(&mut self)->Result<Option<EditorSnapshot>,String>{match self.editor.as_mut(){None=>Ok(None),Some(editor)=>{let empty=EditorCheckpoint{undo:Vec::new(),redo:Vec::new()};Ok(Some(editor.restore_checkpoint(self.committed_editing.as_ref().unwrap_or(&empty))?))}}}
    pub fn gesture(&mut self,event:&Value)->Result<EditorSnapshot,String>{self.editor.as_mut().ok_or("Call beginEditing before editing the document.")?.gesture(event,&mut self.pointer)}
    pub fn grouped_gesture(&mut self,event:&Value)->Result<EditorSnapshot,String>{self.editor.as_mut().ok_or("Call beginEditing before editing the document.")?.grouped_gesture(event,&mut self.pointer)}
    pub fn grouped_gestures(&mut self, events: &[Value]) -> Result<EditorSnapshot, String> {
        self.editor.as_mut().ok_or("Call beginEditing before editing the document.")?.grouped_gestures(events, &mut self.pointer)
    }
    pub fn grouped_undo_edit(&mut self)->Result<EditorSnapshot,String>{self.editing_session()?.grouped_undo()}
    pub fn grouped_redo_edit(&mut self)->Result<EditorSnapshot,String>{self.editing_session()?.grouped_redo()}
    pub fn undo_edit(&mut self)->Result<EditorSnapshot,String>{self.editing_session()?.undo()}
    pub fn redo_edit(&mut self)->Result<EditorSnapshot,String>{self.editing_session()?.redo()}
    pub fn revert_edits(&mut self)->Result<EditorSnapshot,String>{self.editing_session()?.revert()}
    pub fn background_state(&self)->BackgroundSnapshot{self.background.snapshot()}
    pub fn begin_background_editing(&mut self)->Result<BackgroundSnapshot,String>{let background=self.background.begin()?;if let Some(editor)=self.editor.as_mut(){editor.end_editing()}Ok(background)}
    pub fn toggle_background(&mut self,point:[f64;2])->Result<BackgroundSnapshot,String>{let map=self.state.segmentation.as_ref();self.background.toggle(point,map.map_or(0,|m|m.width as i32),map.map_or(0,|m|m.height as i32),map.and_then(|m|m.indices.as_deref()).unwrap_or(&[]),self.state.contours.as_ref())}
    pub fn background_gesture(&mut self,event:&Value)->Result<BackgroundSnapshot,String>{let map=self.state.segmentation.as_ref();self.background.gesture(event,map.map_or(0,|m|m.width as i32),map.map_or(0,|m|m.height as i32),map.and_then(|m|m.indices.as_deref()).unwrap_or(&[]),self.state.contours.as_ref(),&mut self.pointer)}
    pub fn undo_background(&mut self)->BackgroundSnapshot{self.background.undo()}
    pub fn redo_background(&mut self)->BackgroundSnapshot{self.background.redo()}
    pub fn revert_background(&mut self)->BackgroundSnapshot{self.background.revert()}
    pub fn finish_background_editing(&mut self)->BackgroundSnapshot{self.background.finish()}
    /// Explicit API commit retains its checkpoint-before-processing semantics.
    pub fn commit_editing(&mut self)->Result<DocumentSnapshot,String>{
        self.editing_session()?;
        self.save_editing_checkpoint();
        self.apply_editing()
    }
    /// Advanced Next applies pixels without advancing the document Back checkpoint.
    pub fn apply_editing(&mut self)->Result<DocumentSnapshot,String>{
        let editor=self.editing_session()?.snapshot();self.editor.as_mut().unwrap().end_editing();self.background.finish();
        if editor.key!=self.state.stage_keys.segmentation_edits{self.automatic_premultiplied_colors=false;let colors:Vec<[u8;4]>=editor.bgra.chunks_exact(4).map(|c|[c[0],c[1],c[2],c[3]]).collect();let (palette,labels)=crate::region_data::palette_from_byte_colors(&colors);let previous:Vec<_>=(0..palette.len()/4).map(|i|crate::region_data::RegionStatistic{count:0,sums:[0.0;4],color_index:i as i32}).collect();let(indices,statistics)=crate::region_data::rebuild_connected_regions(editor.width,&editor.bgra,&labels,Some(&previous));self.state.segmentation=Some(SegmentationSnapshot{width:editor.width,height:editor.height,indices:Some(indices),palette:palette.clone(),counts:statistics.iter().map(|r|r.count as i32).collect(),color_indices:statistics.iter().map(|r|r.color_index).collect()});self.region_palette=Some(palette);self.region_identity=self.region_identity.wrapping_add(1);self.state.stage_keys.segmentation_edits=editor.key;self.state.contours=None;self.state.smoothing=None;self.state.fitting=None}Ok(self.snapshot())
    }
    pub fn finish_editing(&mut self,input:&Value,observer:Option<&mut DocumentObserver>)->Result<DocumentSnapshot,String>{self.finish_editing_with_observers(input,observer,None)}
    pub fn finish_editing_with_observers(&mut self,input:&Value,mut observer:Option<&mut DocumentObserver>,mut on_stage:Option<&mut dyn FnMut(&str,&TaskResult)->Result<(),String>>)->Result<DocumentSnapshot,String>{
        let settings=read_document_settings(input).map_err(|e|e.to_string())?;self.commit_editing()?;
        for stage in ["smoothing","fitting"]{
            let result=self.run_task(stage,&Value::Object(settings.to_json()),observer.as_mut().map(|o|&mut **o as &mut DocumentObserver))?;
            if result.did_work&&result.state.status==2{return Err(CANCEL_TASK.into())}
            if let Some(cb)=on_stage.as_deref_mut(){cb(stage,&result)?}
        }
        Ok(self.snapshot())
    }
}

impl DocumentSnapshot{
    pub fn to_json(&self)->Value{
        let raster=|r:&OwnedImage|json!({"width":r.width,"height":r.height,"bgra":r.bgra});
        let mut original=raster(&self.original);
        let mut source=raster(&self.source);
        if self.original.width==0{original["matte"]=json!(0);source["matte"]=json!(0)}
        let segmentation=self.segmentation.as_ref().map(|m|json!({"width":m.width,"height":m.height,"indices":m.indices,"palette":m.palette,"counts":m.counts,"colorIndices":m.color_indices}));
        let smoothing=self.smoothing.as_ref().map(|s|json!({"borderCounts":s.border_counts,"referencePositions":s.reference_positions,"penaltyCounts":s.penalty_counts}));
        let fitting=self.fitting.as_ref().map(|f|json!({"complete":f.complete,"geometry":f.geometry.to_json(),"cubicAvailability":f.cubic_availability,"outputChains":f.output_chains.as_ref().map(|c|json!({"children":c.children,"holes":c.holes}))}));
        json!({"original":original,"source":source,"working":raster(&self.working),"settings":self.settings.to_json(),"classification":{"category":self.classification.category,"quality":self.classification.quality,"paletteMode":self.classification.palette_mode,"colorCount":self.classification.color_count},"parameters":self.parameters,"stageKeys":{"palette":self.stage_keys.palette,"reservedC0":self.stage_keys.reserved_c0,"segmentation":self.stage_keys.segmentation,"segmentationEdits":self.stage_keys.segmentation_edits,"smoothing":self.stage_keys.smoothing,"fitting":self.stage_keys.fitting},"completed":self.completed,"scores":self.scores,"palettes":self.palettes,"segmentation":segmentation,"contours":self.contours.as_ref().map(|c|c.to_json()),"smoothing":smoothing,"fitting":fitting,"processed":self.processed,"status":self.status,"progress":self.progress,"cancelled":self.cancelled,"randomState":self.random_state})
    }
}

#[cfg(test)]
mod checkpoint_tests{
    use super::*;

    #[test]
    fn decoded_source_rejects_zero_jpeg_span_before_replacing_source() {
        let mut document = CoreSession::default().create_document();
        let original = vec![255; 16];
        document.set_source(2, 2, &original, false, 0.).unwrap();
        let invalid = crate::pixel_input::DecodedImage {
            width: 2, height: 2, bgra: vec![0; 16], has_alpha: false,
            format: "jpeg", jpeg_block_span: Some(0), jpeg_quantization: None,
        };
        assert_eq!(document.set_decoded_source(&invalid, 0.), Err("JPEG block span must be positive.".into()));
        assert_eq!(document.state.original.bgra, original);
    }


    #[test]
    fn cancelled_final_copy_preserves_settings_and_both_histories(){
        let pixels=vec![255;16];
        let mut document=CoreSession::default().create_document();
        document.editor=Some(SegmentationEditor::new(2,2,&pixels,&pixels,&[0.0,0.0,0.0,1.0],&[0.0,0.0,0.0,1.0],0).unwrap());
        document.edit(&json!({"tool":"fill","x":0,"y":0,"color":[0,0,0,1]})).unwrap();
        document.undo_edit().unwrap();
        document.save_editing_checkpoint();
        let saved=document.editing_state().unwrap();
        document.redo_edit().unwrap();
        let before=document.state.settings.clone();
        let mut requested=before.clone();requested.complexity=7;
        document.request_cancel();
        assert!(!document.finish_cancellable_task(requested.clone()));
        assert_eq!(document.state.settings,before);
        assert_eq!(document.state.status,2);
        assert_eq!(document.state.progress,100);
        assert!(document.snapshot().cancelled);
        assert_eq!(document.restore_committed_editing().unwrap().unwrap(),saved);
        document.redo_edit().unwrap();
        document.begin_task();
        assert!(document.finish_cancellable_task(requested.clone()));
        assert_eq!(document.state.settings,requested);
        assert_eq!(document.state.status,0);
        assert!(!document.editing_changed());
    }
}


#[cfg(test)]
mod shading_tests {
    use super::*;

    fn coarse_jpeg(width: i64, height: i64, pixels: &[u8]) -> crate::pixel_input::DecodedImage {
        // The native encoder uses quality 75. Double its first luma quantizer
        // to make the two known DC levels coarse enough for palette recovery.
        let mut bytes = crate::bitmap_codecs::encode_jpeg(width, height, pixels).unwrap();
        let dqt = bytes.windows(2).position(|pair| pair == [0xff, 0xdb]).unwrap();
        bytes[dqt + 5] *= 2;
        crate::jpeg_input::decode_jpeg(&bytes).unwrap()
    }

    #[test]
    fn jpeg_stripes_survive_a_flat_luma_and_neutral_chroma_mean() {
        // The checkerboard selects automatic local color. The lower left
        // block alternates two colors with the same rounded Y and gray mean.
        let pixels: Vec<_> = (0..96 * 64).flat_map(|i| {
            let (x, y) = (i % 96, i / 96);
            let dark = if y < 24 { (x / 4 + y / 4) % 2 == 1 } else { x < 48 };
            let gray = if dark { 112 } else { 144 };
            if x < 16 && y >= 48 {
                if x % 4 < 2 { [164, 102, 112, 255] } else { [60, 122, 112, 255] }
            } else {
                [gray, gray, gray, 255]
            }
        }).collect();
        let image = coarse_jpeg(96, 64, &pixels);
        let mut doc = CoreSession::default().create_document();
        doc.set_decoded_source(&image, 0.).unwrap();
        let trace = doc.run_automatic_with_observers(&json!({"extension":"jpg"}), None, None).unwrap();
        assert_eq!(trace.settings.palette_mode, 2);
        let svg = doc.export_svg(&Default::default()).unwrap();
        assert!(svg.split("fill=\"#").skip(1).any(|s| {
            let rgb = s.split('"').next().unwrap().as_bytes();
            rgb.len() == 6 && rgb[..2] != rgb[4..]
        }), "the gray palette erased the blue stripes");
    }

    #[test]
    fn jpeg_inks_preserve_published_settings_and_manual_segmentation() {
        let pixels: Vec<_> = (0..32 * 16).flat_map(|i| {
            let luma = if i % 32 < 16 { 96 } else { 160 };
            [luma, luma, luma, 255]
        }).collect();
        let image = coarse_jpeg(32, 16, &pixels);
        let mut doc = CoreSession::default().create_document();
        doc.set_decoded_source(&image, 0.).unwrap();
        let settings = DocumentSettings {
            category: 2, quality: 2, palette_mode: 2, background_mode: 0, ..Default::default()
        };
        let selection = AutomaticSelection {
            settings: settings.clone(), palette_count: None, recommended_background_mode: 0,
        };
        let mut observe = |_: &str, task: &TaskResult, published: &AutomaticSelection| {
            assert_eq!(published.settings, settings);
            assert_eq!(task.state.settings, settings);
            assert_eq!(published.palette_count, None);
            Ok(())
        };
        doc.run_paint_stages(&selection, true, None, Some(&mut observe)).unwrap();
        let palette = &doc.state.segmentation.as_ref().unwrap().palette;
        assert_eq!(palette_bytes(palette), [[64, 64, 64, 255], [192, 192, 192, 255]]);
        let manual = doc.run_task("segmentation", &Value::Object(settings.to_json()), None).unwrap();
        assert!(manual.did_work);
        assert!(!doc.run_task("segmentation", &Value::Object(settings.to_json()), None).unwrap().did_work);
    }

    #[test]
    fn automatic_paint_respects_an_explicit_batch_background() {
        use crate::bitmap_raster::{BitmapScene, render_bitmap_painted};
        let w = 48;
        for rounded in [false, true] {
            let pixels: Vec<_> = (0..w * w)
                .flat_map(|i| {
                    let (x, y) = (i % w, i / w);
                    let ink = if rounded {
                        libm::hypot(x as f64 - 23.5, y as f64 - 23.5) <= 20.
                    } else {
                        (8..40).contains(&x) && (7..41).contains(&y)
                    };
                    // The shade of the disc bends, so that no ramp of two colors follows it.
                    let shade = if rounded { (x * x / 24) as u8 } else { 2 * x as u8 };
                    if ink { [42 + shade, 87, 252 - shade * 3 / 2, 255] } else { [0; 4] }
                })
                .collect();
            let mut doc = CoreSession::default().create_document();
            doc.set_source(w, w, &pixels, true, 0.).unwrap();
            let selection = AutomaticSelection {
                settings: DocumentSettings {
                    category: 1,
                    quality: 0,
                    palette_mode: 2,
                    background_mode: 1,
                    background: [0., 1., 0., 1.],
                    ..Default::default()
                },
                palette_count: None,
                recommended_background_mode: 0,
            };
            doc.run_paint_stages(&selection, true, None, None).unwrap();
            let fitted = doc.state.fitting.as_ref().unwrap();
            // The partition already fits the rectangle more accurately.
            // A shaded disc benefits from one continuous silhouette.
            let surface = &fitted.geometry.layers.as_ref().unwrap().surface;
            assert_eq!(surface.is_some(), rounded);
            let scene = BitmapScene {
                geometry: &fitted.geometry,
                width: 48,
                height: 48,
                scale: 1.,
                has_alpha: true,
                hidden_regions: &[],
            };
            let preview = render_bitmap_painted(&scene, Some(&fitted.paints)).unwrap();
            assert_eq!(&preview.bgra[0..4], &[0, 255, 0, 255]);
            assert!(preview.bgra.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        }
    }

    #[test]
    fn a_thin_shaded_outline_keeps_its_width_and_color() {
        // A two-pixel frame darkens down the page. It encloses no sample of its own.
        let w = 64;
        let shade = |y: usize| 150 - 2 * y as u8;
        let on_frame = |x: usize, y: usize| {
            let ring = |a: usize| (a..w - a).contains(&x) && (a..w - a).contains(&y);
            ring(8) && !ring(10)
        };
        let pixels: Vec<u8> = (0..w * w)
            .flat_map(|i| {
                let (x, y) = (i % w, i / w);
                let v = if on_frame(x, y) { shade(y) } else { 255 };
                [v, v, v, 255]
            })
            .collect();
        let mut doc = CoreSession::default().create_document();
        doc.set_source(w, w, &pixels, true, 0.).unwrap();
        let selection = AutomaticSelection {
            settings: DocumentSettings { category: 1, quality: 0, palette_mode: 2, ..Default::default() },
            palette_count: None,
            recommended_background_mode: 0,
        };
        doc.run_paint_stages(&selection, true, None, None).unwrap();
        let fitted = doc.state.fitting.as_ref().unwrap();
        let areas = crate::curve_coverage::material_areas(&fitted.geometry, w, w);
        for (x, y) in [(8, 20), (9, 20), (8, 44), (9, 44), (30, 8), (30, 9), (30, 54), (30, 55)] {
            let p = y * w + x;
            let (id, cover) = areas
                .iter()
                .enumerate()
                .flat_map(|(id, area)| area.iter().filter(|a| a.0 == p).map(move |a| (id, a.1)))
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .unwrap();
            let center = [x as f64 + 0.5, y as f64 + 0.5];
            let level = fitted.paints.get(&id)
                .map_or(f64::from(fitted.geometry.regions[id].bgra[0]), |paint| paint.rgb_at(center)[0]);
            assert!(cover > 0.97, "{x} {y} covered {cover}");
            assert!((level - f64::from(shade(y))).abs() <= 2., "{x} {y} painted {level}, not {}", shade(y));
        }
    }

    #[test]
    fn automatic_trace_keeps_translucent_ink_distinct_from_clear() {
        for alpha in [1, 4, 11, 128] {
            let pixels: Vec<u8> = (0..288)
                .flat_map(|i| [0, 0, 0, if (3..8).contains(&(i % 12)) { alpha } else { 0 }]).collect();
            let mut doc = ImageDocument::new(CoreSession::default());
            doc.set_source(12, 24, &pixels, true, 0.).unwrap();
            let trace = doc.run_automatic(&json!({"extension": "png"})).unwrap();
            assert_eq!(trace.palette_count, Some(trace.settings.palette.len() / 4));
            assert!(trace.state.contours.unwrap().regions.iter()
                .any(|region| region.bgra[3] == alpha && region.pixel_count == 120));
            assert!(doc.export_svg(&Default::default()).unwrap().contains("<path"));
            let pdf = doc.export_pdf(&Default::default()).unwrap();
            assert!(String::from_utf8_lossy(&pdf).contains(&format!("/Vmt{alpha} gs")));
        }
    }

    #[test]
    fn palette_cache_retains_its_input_after_the_working_raster_changes() {
        let mut document = ImageDocument::new(CoreSession::default());
        let shades: Vec<u8> = (0..48 * 36).flat_map(|i| {
            if i >= 48 * 12 { return [0; 4]; }
            let gray = (i % 48) as u8 * 5;
            [gray, gray, gray, 255]
        }).collect();
        document.set_source(48, 36, &shades, true, 0.).unwrap();
        let settings = DocumentSettings { category: 1, quality: 0, palette_mode: 1, ..Default::default() };
        let mut controls = Value::Object(settings.to_json());
        controls["lower"] = json!(2);
        controls["upper"] = json!(2);
        assert!(document.run_task("palette", &controls, None).unwrap().did_work);
        let decide = |doc: &ImageDocument| {
            let mut selection = AutomaticSelection {
                settings: settings.clone(), palette_count: None, recommended_background_mode: 0,
            };
            doc.apply_selected_palette(&mut selection, 2, true);
            selection.settings.palette_mode
        };
        assert_eq!(decide(&document), 2);
        let mut flexible = controls.clone();
        flexible["paletteMode"] = json!(2);
        let palette = document.selected_palette(2);
        let paint = palette.as_chunks::<4>().0.iter().max_by(|a,b| a[3].total_cmp(&b[3])).unwrap();
        flexible["backgroundMode"] = json!(1);
        flexible["background"] = json!([paint[0], paint[1], paint[2], 1.]);
        document.run_task("segmentation", &flexible, None).unwrap();
        assert!(!fixed_palette_misses_shading(&document.state.working, &palette));
        assert!(!document.run_task("palette", &controls, None).unwrap().did_work);
        assert_eq!(decide(&document), 2);
    }

    #[test]
    fn distinguish_slow_shading_from_antialiased_edges() {
        let palette = [0., 0., 0., 1., 1., 1., 1., 1.];
        let make_image = |row: &[u8]| OwnedImage {
            width: row.len(),
            height: 3,
            bgra: row.iter().cycle().take(3 * row.len())
                .flat_map(|&value| [value, value, value, 255]).collect(),
        };
        assert!(!fixed_palette_misses_shading(&make_image(&[0, 0, 128, 255, 255]), &palette));
        assert!(fixed_palette_misses_shading(&make_image(&[60, 63, 65, 67, 70]), &palette));
        let gray_and_clear = [0., 0., 0., 0., 0.5, 0.5, 0.5, 1.];
        assert!(fixed_palette_misses_shading(&make_image(&[80, 180, 80, 180, 80]), &gray_and_clear));
    }
}
