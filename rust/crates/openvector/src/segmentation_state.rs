//! Document-owned live segmentation state and recovered progress ranges.
use std::sync::LazyLock;
use serde_json::Value;
use crate::region_data::Raster;
use crate::segmentation::{ProgressUpdate,segment_regions};

#[derive(Debug,Clone,Copy,PartialEq,Eq,Default)]
pub(crate) enum PaintSelection {
    #[default]
    Configured,
    /// Automatic colors on a JPEG that flat inks may explain. Uses the fixed
    /// palette, or one recovered from the JPEG when colors are unrestricted.
    JpegPlateaus,
    Local,
}

static PROGRESS:LazyLock<Value>=LazyLock::new(||serde_json::from_str(include_str!("../../../../src/segmentation-progress-data.json")).expect("checked-in segmentation progress data"));
#[derive(Debug,Clone,PartialEq)]
pub struct SegmentationSnapshot {
    pub width:usize,pub height:usize,pub indices:Option<Vec<i32>>,pub palette:Vec<f32>,pub counts:Vec<i32>,pub color_indices:Vec<i32>,
}
#[derive(Debug,Clone,Copy,PartialEq)]
pub struct SegmentationProgress {pub phase:i32,pub substep:i32,pub counter:i32,pub fraction:f64,pub percent:i32,pub minimum_pixels:Option<u32>}
#[derive(Debug,Clone)]
pub struct SegmentationState {state:SegmentationSnapshot}
impl SegmentationState {
    pub fn new(previous:Option<&SegmentationSnapshot>,width:usize,height:usize,palette:Option<&[f32]>)->Self {
        let same=previous.is_some_and(|p|p.width==width&&p.height==height);
        Self{state:SegmentationSnapshot{width,height,indices:if same{previous.and_then(|p|p.indices.clone())}else{None},palette:palette.map(<[f32]>::to_vec).unwrap_or_else(||previous.map_or_else(Vec::new,|p|p.palette.clone())),counts:previous.map_or_else(Vec::new,|p|p.counts.clone()),color_indices:previous.map_or_else(Vec::new,|p|p.color_indices.clone())}}
    }
    pub fn snapshot(&self)->&SegmentationSnapshot {&self.state}
    pub fn into_snapshot(self)->SegmentationSnapshot {self.state}
    pub fn run(&mut self,raster:Raster<'_>,parameters:&mut Value,palette:Option<&[f32]>,on_progress:&mut dyn FnMut(SegmentationProgress,&SegmentationSnapshot)->Result<(),String>)->Result<&SegmentationSnapshot,String>{
        self.run_with_paints(raster,parameters,palette,PaintSelection::Configured,None,&mut |event, live, _| on_progress(event, live))
    }
    pub(crate) fn run_with_paints(&mut self,raster:Raster<'_>,parameters:&mut Value,palette:Option<&[f32]>,selection:PaintSelection,jpeg_partition:Option<&crate::jpeg_partition::PartitionProposal>,on_progress:&mut dyn FnMut(SegmentationProgress,&SegmentationSnapshot,bool)->Result<(),String>)->Result<&SegmentationSnapshot,String>{
        let profile=format!("segmentation-{}-{}",if palette.is_some() && selection!=PaintSelection::Local{"fixed"}else{"unlimited"},if parameters["Shared::is_anti_aliased"].as_f64()==Some(1.0){"antialiased"}else{"aliased"});
        let ranges=&PROGRESS["profiles"][&profile];let mut previous: Option<SegmentationProgress> = None;
        let state=&mut self.state;
        let mut checkpoint=|phase:i32,substep:i32,counter:i32,updated:ProgressUpdate<'_>|->Result<(),String>{
            if let Some(v)=updated.indices{state.indices=Some(v.to_vec());}if let Some(v)=updated.palette{state.palette=v.to_vec();}if let Some(v)=updated.counts{state.counts=v.to_vec();}if let Some(v)=updated.color_indices{state.color_indices=v.to_vec();}
            // Both JPEG partitioning and shading fits poll the observer
            // between updates without cloning the same snapshot again.
            if let Some(event) = previous
                && (event.phase, event.substep, event.counter) == (phase, substep, counter)
            {
                return if jpeg_partition.is_some() {
                    on_progress(event, state, false)
                } else { Ok(()) };
            }
            let key=format!("{phase}:{substep}");let range=ranges[&key].as_array().ok_or_else(||format!("Unrecovered segmentation progress range: {profile}/{key}."))?;
            let (start,end,lower,upper)=(range[0].as_f64().unwrap(),range[1].as_f64().unwrap(),range[2].as_f64().unwrap(),range[3].as_f64().unwrap());
            let count=counter as f64;let fraction=if count<=lower{start}else if count>=upper{end}else{(end-start)*((count-lower)/(upper-lower))+start};
            let event = SegmentationProgress{phase,substep,counter,fraction,percent:(fraction*100.0+0.5).floor() as i32,minimum_pixels:updated.minimum_pixels};
            previous = Some(event);
            on_progress(event, state, true)
        };
        checkpoint(2,-1,0,ProgressUpdate::default())?;
        match selection {
            PaintSelection::Configured | PaintSelection::JpegPlateaus => segment_regions(raster,raster,parameters,palette,selection,Some(&mut checkpoint))?,
            PaintSelection::Local => crate::segmentation::segment_local(raster,parameters,palette,jpeg_partition,Some(&mut checkpoint))?,
        };
        Ok(&self.state)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn jpeg_wait_checkpoint_reaches_the_document_observer() {
    let raster = Raster { width: 1, height: 2, bgra: &[255; 8] };
    let proposal = crate::jpeg_partition::PartitionProposal::Plateaus {
        pixels: raster.bgra.to_vec(), block_span: 8,
    };
    let mut parameters = crate::settings::resolve_parameters(&serde_json::json!({
        "stage": "segmentation", "mode": "basic", "category": "photograph", "quality": "low"
    })).unwrap();
    let mut owner = SegmentationState::new(None, 1, 2, None);
    let mut counters = Vec::new();
    let result = owner.run_with_paints(raster, &mut parameters, None, PaintSelection::Local,
        Some(&proposal), &mut |event, _, changed| {
            if (event.phase, event.substep) == (3, 1) {
                counters.push(event.counter);
                if counters.len() == 3 {
                    assert!(!changed);
                    return Err("cancel".into());
                }
            }
            Ok(())
        });
    assert_eq!(result.unwrap_err(), "cancel");
    assert_eq!(counters, [0, 13, 13]);
}

#[test]
fn jpeg_shading_can_be_cancelled_before_the_next_snapshot() {
    let raster = Raster { width: 8, height: 8, bgra: &[255; 8 * 8 * 4] };
    let noise = crate::jpeg_partition::BlockNoise::uniform(8, 8, 1., 1., 1.);
    let proposal = crate::jpeg_partition::PartitionProposal::Shading(noise);
    let mut parameters = crate::settings::resolve_parameters(&serde_json::json!({
        "stage": "segmentation", "mode": "basic", "category": "photograph", "quality": "low"
    })).unwrap();
    let mut owner = SegmentationState::new(None, 8, 8, None);
    let result = owner.run_with_paints(raster, &mut parameters, None, PaintSelection::Local,
        Some(&proposal), &mut |_, _, changed| {
            if changed { Ok(()) } else { Err("cancel".into()) }
        });
    assert_eq!(result.unwrap_err(), "cancel");
}
