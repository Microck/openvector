//! Native region initialization, optimization and anti-alias dispatch.
use crate::region_data::{Raster, RegionStatistic, rebuild_connected_regions, repair_diagonal_map, palette_from_byte_colors};
use crate::segmentation_state::PaintSelection;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct RegionSnapshot {
    pub indices: Vec<i32>, pub counts: Vec<i32>, pub sums: Vec<f32>,
    pub color_indices: Vec<i32>, pub active_count: usize,
}
#[derive(Debug, Clone, PartialEq)]
pub struct SegmentResult {
    pub indices: Vec<i32>, pub counts: Vec<i32>, pub sums: Vec<f32>,
    pub palette: Vec<f32>, pub color_indices: Vec<i32>,
}
#[derive(Default, Clone, Copy)]
pub struct ProgressUpdate<'a> {
    pub indices: Option<&'a [i32]>, pub counts: Option<&'a [i32]>,
    pub palette: Option<&'a [f32]>, pub color_indices: Option<&'a [i32]>,
    pub minimum_pixels: Option<u32>,
}
pub type ProgressSink<'a> = dyn FnMut(i32, i32, i32, ProgressUpdate<'_>) -> Result<(), String> + 'a;
pub(crate) fn publish(sink: &mut Option<&mut ProgressSink<'_>>, phase: i32, substep: i32, counter: i32, update: ProgressUpdate<'_>) -> Result<(), String> {
    if let Some(sink) = sink.as_deref_mut() { sink(phase, substep, counter, update)?; }
    Ok(())
}
pub(crate) fn counter(value: usize, total: usize) -> i32 {
    if total == 0 { return 0; }
    (50.0 * value as f64 / total as f64).round() as i32
}
pub(crate) fn nonnegative(value: f64, name: &str) -> Result<f32, String> {
    if !value.is_finite() || value < 0.0 || !(value as f32).is_finite() { return Err(format!("{name} must be a finite nonnegative float32 number.")); }
    Ok(value as f32)
}
pub(crate) fn parameter(parameters: &Value, name: &str) -> Result<f32, String> {
    nonnegative(parameters[name].as_f64().unwrap_or(f64::NAN), name)
}
fn norm(v: [f32; 4]) -> f32 { ((v[0]*v[0] + v[1]*v[1]) + v[2]*v[2]) + v[3]*v[3] }
fn merge_cost(a: u32, first: &[f32; 4], b: u32, second: &[f32; 4]) -> f32 {
    let merged = std::array::from_fn(|c| first[c]+second[c]);
    (norm(*first)/a as f32 + norm(*second)/b as f32) - norm(merged)/(a+b) as f32
}
pub fn region_color_merge_cost(counts: [i64; 2], sums: [[f64; 4]; 2]) -> Result<f32, String> {
    if counts.iter().any(|&v| v < 1 || v > i32::MAX as i64) || counts[0]+counts[1] > i32::MAX as i64 { return Err("Merge cost needs two positive int32 counts whose sum fits int32.".into()); }
    if sums.iter().flatten().any(|v| !v.is_finite() || !(*v as f32).is_finite()) { return Err("Region sums must be finite float32 numbers.".into()); }
    Ok(merge_cost(counts[0] as u32, &sums[0].map(|v| v as f32), counts[1] as u32, &sums[1].map(|v| v as f32)))
}
#[derive(Default, Clone, Copy)]
struct Tile { sums: [f64; 4], squares: [f64; 4], count: usize, cost: f64 }
fn paint(labels: &mut [i32], width: usize, height: usize, x: usize, y: usize, size: usize, next: &mut i32) {
    for row in y..height.min(y+size) { for column in x..width.min(x+size) { labels[row*width+column] = *next; } }
    *next = next.wrapping_add(1);
}
fn tile(r: Raster<'_>, labels: &mut [i32], next: &mut i32, x: usize, y: usize, size: usize, top: bool, threshold: f32) -> Tile {
    let mut out = Tile::default();
    if x >= r.width || y >= r.height { return out; }
    if size == 1 {
        for c in 0..4 { out.sums[c] = r.bgra[(y*r.width+x)*4+c] as f64 * (1.0/255.0); out.squares[c] = out.sums[c]*out.sums[c]; }
        out.count = 1; return out;
    }
    let half = size/2;
    let quadrants = [(x,y),(x+half,y),(x,y+half),(x+half,y+half)];
    let mut children = [Tile::default(); 4];
    for (i, &(column,row)) in quadrants.iter().enumerate() {
        children[i] = tile(r, labels, next, column, row, half, false, threshold);
        out.count += children[i].count;
        for c in 0..4 { out.sums[c] += children[i].sums[c]; out.squares[c] += children[i].squares[c]; }
    }
    let mut squared = 0.0; let mut length = 0.0;
    for c in 0..4 { squared += out.squares[c]; length += out.sums[c]*out.sums[c]; }
    out.cost = (squared-length/out.count as f64)/out.count as f64;
    if out.cost > threshold as f64 {
        for (i,&(column,row)) in quadrants.iter().enumerate() { if children[i].cost <= threshold as f64 { paint(labels,r.width,r.height,column,row,half,next); } }
    } else if top { paint(labels,r.width,r.height,x,y,size,next); }
    out
}
fn initialize(r: Raster<'_>, threshold: f32, sink: &mut Option<&mut ProgressSink<'_>>) -> Result<Vec<i32>,String> {
    let mut labels: Vec<i32> = (0..r.width*r.height).map(|v|v as i32).collect(); let mut next = labels.len() as i32;
    for y in (0..r.height).step_by(16) {
        publish(sink,3,0,counter(y,r.height),ProgressUpdate { indices:Some(&labels),..Default::default() })?;
        for x in (0..r.width).step_by(16) { tile(r,&mut labels,&mut next,x,y,16,true,threshold); }
    }
    Ok(labels)
}
pub fn initialize_regions(width: i64, height: i64, bgra: &[u8], threshold: f64) -> Result<Vec<i32>,String> {
    let r = crate::region_data::read_raster_input(width,height,bgra).map_err(|e|e.0)?;
    initialize(r,nonnegative(threshold,"Region threshold")?, &mut None)
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptimizerMode { Axis, Eight, Small }
#[derive(Debug, Clone)]
pub struct RegionOptimizer {
    width: usize, height: usize, bgra: Vec<u8>, indices: Vec<i32>, parents: Vec<i32>,
    statistics: Vec<RegionStatistic>, final_lambda: f32, minimum_pixels: u32, palette: Option<Vec<f32>>,
}
impl RegionOptimizer {
    pub fn new(width: i64, height: i64, bgra: &[u8], regions: &[i64], final_lambda: f64, minimum_pixels: i64) -> Result<Self,String> {
        let (r, labels) = crate::region_data::read_region_input(width,height,bgra,regions).map_err(|e|e.0)?;
        if !(0..=i32::MAX as i64).contains(&minimum_pixels) { return Err("minimumPixels must be a nonnegative int32 value.".into()); }
        Ok(Self::owned(r,labels,nonnegative(final_lambda,"finalLambda")?,minimum_pixels as u32,None))
    }
    fn owned(r: Raster<'_>, indices: Vec<i32>, final_lambda: f32, minimum_pixels: u32, palette: Option<Vec<f32>>) -> Self {
        let statistics = palette.as_ref().map_or_else(Vec::new,|p| (0..p.len()/4).map(|i|RegionStatistic {count:0,sums:[0.0;4],color_index:i as i32}).collect());
        let mut out = Self {width:r.width,height:r.height,bgra:r.bgra.to_vec(),indices,parents:Vec::new(),statistics,final_lambda,minimum_pixels,palette};
        out.rebuild_connected(); out
    }
    fn rebuild_connected(&mut self) {
        let (indices,statistics) = rebuild_connected_regions(self.width,&self.bgra,&self.indices, self.palette.as_ref().map(|_|self.statistics.as_slice()));
        self.indices=indices; self.parents=vec![-1;statistics.len()]; self.statistics=statistics;
    }
    fn root(&mut self, pixel: usize) -> usize {
        let original = self.indices[pixel] as usize; let mut root=original;
        while self.parents[root]>=0 { root=self.parents[root] as usize; }
        if root!=original { self.parents[original]=root as i32; self.indices[pixel]=root as i32; }
        root
    }
    fn merge(&mut self,first:usize,second:usize) {
        self.parents[second]=first as i32; self.statistics[first].count+=self.statistics[second].count; self.statistics[second].count=0;
        for c in 0..4 { self.statistics[first].sums[c]+=self.statistics[second].sums[c]; self.statistics[second].sums[c]=0.0; }
    }
    fn move_pixel(&mut self,pixel:usize,first:usize,second:usize) {
        self.indices[pixel]=second as i32; self.statistics[first].count-=1;self.statistics[second].count+=1;
        for c in 0..4 {let value=self.bgra[pixel*4+c] as f32*(1.0f32/255.0); self.statistics[second].sums[c]+=value;self.statistics[first].sums[c]-=value;}
    }
    fn pixel_cost(&self,pixel:usize,region:usize)->f32 {
        let stat=&self.statistics[region];let scale=255.0f32/stat.count as f32;
        norm(std::array::from_fn(|c|self.bgra[pixel*4+c] as f32-stat.sums[c]*scale))
    }
    pub fn iterate(&mut self,lambda:f64,mode:OptimizerMode,minimum_pixels:Option<i64>)->Result<(),String> {
        let lambda=nonnegative(lambda,"lambda")?;
        let minimum=minimum_pixels.unwrap_or(self.minimum_pixels as i64);
        if !(0..=i32::MAX as i64).contains(&minimum) {return Err("Pass minimumPixels must be a nonnegative int32 value.".into());}
        let directions=if mode==OptimizerMode::Eight { &crate::blend_solver::EIGHT_DIRECTIONS[..] } else { &crate::blend_solver::EIGHT_DIRECTIONS[..2] };
        for y in 0..self.height { for x in 0..self.width {
            let pixel=y*self.width+x;let mut first=self.root(pixel);
            for &(dx,dy) in directions {
                let (column,row)=(x as i64+dx,y as i64+dy);
                if column<0||row<0||column>=self.width as i64||row>=self.height as i64 {continue;}
                let neighbor=row as usize*self.width+column as usize;
                // first is already a root. Equal labels therefore need neither
                // a parent lookup nor path compression.
                if self.indices[neighbor] == first as i32 {continue;}
                let second=self.root(neighbor);if first==second {continue;}
                let (a,b)=(&self.statistics[first],&self.statistics[second]);
                let small=a.count<minimum as u32||b.count<minimum as u32;
                if mode==OptimizerMode::Small {if small {self.merge(first,second);}}
                else if merge_cost(a.count,&a.sums,b.count,&b.sums)<lambda || (lambda==self.final_lambda&&small) {self.merge(first,second);}
                else if self.pixel_cost(pixel,second)<self.pixel_cost(pixel,first) {self.move_pixel(pixel,first,second);first=second;}
                else if self.pixel_cost(neighbor,first)<self.pixel_cost(neighbor,second) {self.move_pixel(neighbor,second,first);}
            }
        }} Ok(())
    }
    pub fn rebuild(&mut self) {for pixel in 0..self.indices.len(){self.root(pixel);}self.rebuild_connected();}
    pub fn repair_diagonal_contacts(&mut self) {for pixel in 0..self.indices.len(){self.root(pixel);}repair_diagonal_map(self.width,self.height,&self.bgra,&mut self.indices);}
    pub fn project_palette(&mut self,diagonal:bool)->Result<Vec<f32>,String> {
        if self.palette.is_some(){return Err("Regions already have a projected palette.".into());}
        if self.statistics.iter().any(|s|s.count==0){return Err("Rebuild connected regions before projecting their palette.".into());}
        let colors:Vec<[u8;4]>=self.statistics.iter().map(|s|{
            let scale=(if diagonal{255.0}else{1.0})/s.count as f32;
            std::array::from_fn(|c|{let mean=s.sums[c]*scale;let value=if diagonal{mean as f64}else{mean as f64*255.0+0.5};(value.trunc() as i64&255) as u8})
        }).collect();
        let (palette,ids)=palette_from_byte_colors(&colors);
        for (s,&id) in self.statistics.iter_mut().zip(&ids){s.color_index=id;}
        self.palette=Some(palette.clone());
        if diagonal {
            for pixel in 0..self.indices.len(){let root=self.root(pixel);self.indices[pixel]=self.statistics[root].color_index;}
            self.statistics=(0..palette.len()/4).map(|i|RegionStatistic{count:0,sums:[0.0;4],color_index:i as i32}).collect();self.rebuild_connected();
        } Ok(palette)
    }
    pub fn labels(&mut self)->Vec<i32>{(0..self.indices.len()).map(|p|self.root(p) as i32).collect()}
    pub fn region_count(&self)->usize{self.statistics.len()}
    pub fn snapshot(&mut self)->RegionSnapshot {
        RegionSnapshot {indices:self.labels(),counts:self.statistics.iter().map(|s|s.count as i32).collect(),sums:self.statistics.iter().flat_map(|s|s.sums).collect(),color_indices:self.statistics.iter().map(|s|s.color_index).collect(),active_count:self.statistics.iter().filter(|s|s.count>0).count()}
    }
    fn publish(&self,sink:&mut Option<&mut ProgressSink<'_>>,phase:i32,substep:i32,counter:i32,palette:Option<&[f32]>)->Result<(),String>{publish(sink,phase,substep,counter,ProgressUpdate{indices:Some(&self.indices),palette,..Default::default()})}
}
struct Settings{iterations:usize,renumber:usize,minimum:u32,pre:f32,initial:f32,final_:f32,rise:f32,diagonal:bool,antialias:bool}
fn settings(p:&Value)->Result<Settings,String>{
    if p["Segmenter::size_penalty_weight"].as_f64()!=Some(0.0){return Err("Nonzero size penalties remain under reconstruction.".into());}
    let diagonal=match p["Segmenter::use_over_seg_diag_extr"].as_f64(){Some(0.0)=>false,Some(1.0)=>true,_=>return Err("Segmenter::use_over_seg_diag_extr must be 0 or 1.".into())};
    let mut ints=[0;3];for (i,name) in ["max_iterations","num_iter_btwn_renum","min_num_pixels"].iter().enumerate(){let value=p[format!("Segmenter::{name}")].as_f64().unwrap_or(f64::NAN);if !value.is_finite()||value.fract()!=0.0||value<(if i==2{0.0}else{1.0})||value>i32::MAX as f64{return Err(format!("Segmenter::{name} must be a valid {} int32 value.",if i==2{"nonnegative"}else{"positive"}));}ints[i]=value as usize;}
    let mut floats=[0.0;4];for (i,name) in ["lambda_pre","lambda_initial","lambda_final","rise_fraction"].iter().enumerate(){floats[i]=parameter(p,&format!("Segmenter::{name}"))?;if i>0&&floats[i]==0.0{return Err(format!("Segmenter::{name} must be positive."));}}
    Ok(Settings{iterations:ints[0],renumber:ints[1],minimum:ints[2] as u32,pre:floats[0],initial:floats[1],final_:floats[2],rise:floats[3],diagonal,antialias:p["Shared::is_anti_aliased"].as_f64()==Some(1.0)})
}
fn run_base(r:Raster<'_>,s:&Settings,diagonal:bool,p:&mut Value,sink:&mut Option<&mut ProgressSink<'_>>)->Result<(RegionOptimizer,f32),String>{
    let labels=initialize(r,s.pre,sink)?;let mut optimizer=RegionOptimizer::owned(r,labels,s.final_,s.minimum,None);
    let multiplier=((s.final_ as f64/s.initial as f64).ln()/(s.iterations as f64*s.rise as f64)).exp() as f32;let mut lambda=s.initial;
    if sink.is_some()&&diagonal{p["Segmenter::min_num_pixels"]=Value::from(0);}
    for iteration in 0..s.iterations{publish(sink,3,1,counter(iteration,s.iterations),ProgressUpdate{indices:Some(&optimizer.indices),minimum_pixels:diagonal.then_some(0),..Default::default()})?;optimizer.iterate(lambda as f64,OptimizerMode::Axis,Some(if diagonal{0}else{s.minimum as i64}))?;if (iteration+1)%s.renumber==0{optimizer.rebuild();}lambda*=multiplier;if lambda>s.final_{lambda=s.final_;}}
    if diagonal{optimizer.iterate(lambda as f64,OptimizerMode::Eight,Some(0))?;optimizer.repair_diagonal_contacts();if sink.is_some(){p["Segmenter::min_num_pixels"]=Value::from(s.minimum);}}
    publish(sink,3,2,0,ProgressUpdate{indices:Some(&optimizer.indices),minimum_pixels:diagonal.then_some(s.minimum),..Default::default()})?;optimizer.rebuild();if s.minimum>0{optimizer.iterate(lambda as f64,OptimizerMode::Small,None)?;optimizer.rebuild();}optimizer.publish(sink,3,3,0,None)?;Ok((optimizer,lambda))
}
pub fn presegment_regions(r:Raster<'_>,parameters:&Value)->Result<RegionSnapshot,String>{let s=settings(parameters)?;crate::region_data::read_raster_input(r.width as i64,r.height as i64,r.bgra).map_err(|e|e.0)?;Ok(run_base(r,&s,false,&mut parameters.clone(),&mut None)?.0.snapshot())}
fn finish(mut optimizer:RegionOptimizer,palette:Vec<f32>,lambda:f32,sink:&mut Option<&mut ProgressSink<'_>>)->Result<SegmentResult,String>{
    optimizer.publish(sink,6,-1,0,Some(&palette))?;
    if optimizer.minimum_pixels>0{optimizer.iterate(lambda as f64,OptimizerMode::Small,None)?;optimizer.rebuild();}
    let out=optimizer.snapshot();let result=SegmentResult{indices:out.indices,counts:out.counts,sums:out.sums,color_indices:out.color_indices,palette};
    publish(sink,6,-2,0,ProgressUpdate{indices:Some(&result.indices),counts:Some(&result.counts),palette:Some(&result.palette),color_indices:Some(&result.color_indices),..Default::default()})?;Ok(result)
}
pub(crate) fn validate_palette(palette:&[f32])->Result<(),String>{
    if palette.is_empty()||palette.len()%4!=0{return Err("Palette must contain four normalized BGRA channels per color.".into());}
    if palette.iter().any(|v|!v.is_finite()||!(0.0..=1.0).contains(v)){return Err("Palette channels must be finite numbers from 0 to 1.".into());}
    Ok(())
}
fn quantized_plateau_regions(raster: Raster<'_>, labels: &[i32], block_span: usize) -> Vec<bool> {
    let width = raster.width;
    let height = raster.height;
    let regions = labels.iter().copied().max().unwrap_or(0) as usize + 1;
    let mut distance = vec![0u32; labels.len()];
    // Exclude the region boundary and the image frame before measuring a plateau.
    for y in 1..height.saturating_sub(1) {
        for x in 1..width.saturating_sub(1) {
            let pixel = y * width + x;
            if (y - 1..=y + 1).all(|row| {
                (x - 1..=x + 1).all(|column| labels[row * width + column] == labels[pixel])
            }) {
                distance[pixel] = u32::MAX / 4;
            }
        }
    }
    // Two passes give the chessboard distance to a boundary, so an accepted
    // sample has an entire codec-block-width square of the same region around it.
    for y in 1..height.saturating_sub(1) {
        for x in 1..width.saturating_sub(1) {
            let pixel = y * width + x;
            for neighbor in [pixel - 1, pixel - width - 1, pixel - width, pixel - width + 1] {
                distance[pixel] = distance[pixel].min(distance[neighbor] + 1);
            }
        }
    }
    for y in (1..height.saturating_sub(1)).rev() {
        for x in (1..width.saturating_sub(1)).rev() {
            let pixel = y * width + x;
            for neighbor in [pixel + 1, pixel + width - 1, pixel + width, pixel + width + 1] {
                distance[pixel] = distance[pixel].min(distance[neighbor] + 1);
            }
        }
    }
    let mut counts = vec![0u64; regions];
    let mut sums = vec![[0u64; 3]; regions];
    let mut squares = vec![[0u64; 3]; regions];
    for (pixel, &label) in labels.iter().enumerate() {
        if distance[pixel] as usize <= block_span {
            continue;
        }
        let region = label as usize;
        counts[region] += 1;
        for channel in 0..3 {
            let value = u64::from(raster.bgra[4 * pixel + channel]);
            sums[region][channel] += value;
            squares[region][channel] += value * value;
        }
    }
    (0..regions).map(|region| {
        let count = u128::from(counts[region]);
        counts[region] >= (block_span * block_span) as u64 && (0..3).all(|channel| {
            let sum = u128::from(sums[region][channel]);
            let square = u128::from(squares[region][channel]);
            // Variance <= 1/12, evaluated exactly in byte units without rounding.
            12 * (count * square - sum * sum) <= count * count
        })
    }).collect()
}

#[cfg(test)]
mod plateau_choice_tests {
    use super::*;

    #[test]
    fn a_mixed_edge_and_a_thin_border_can_have_the_same_middle_row() {
        let gray = |value| [value, value, value, 255];
        let inks = [230, 130, 30].map(gray);
        for gap in [false, true] {
            for turn in 0..4 {
                let (width, height) = if turn % 2 == 0 { (16, 5) } else { (5, 16) };
                let at = |x: usize, y: usize| {
                    let row = if turn < 2 { y } else { 4 - y };
                    if turn % 2 == 0 { row * width + x } else { x * width + row }
                };
                let mut labels = [0; 80];
                let mut pixels = [inks[0]; 80];
                for x in 0..16 {
                    let narrow = (4..12).contains(&x);
                    for (y, ink) in [0, 1, if narrow { 2 } else { 1 }, if narrow { 2 } else { 1 }, 2].into_iter().enumerate() {
                        let p = at(x, y);
                        labels[p] = ink;
                        pixels[p] = inks[ink as usize];
                    }
                    // At half coverage, paper and fill give 130 and paper and
                    // border give 180. A solid border also gives 130.
                    if gap && !narrow { pixels[at(x, 1)] = gray(180); }
                }
                let raster = Raster { width, height, bgra: pixels.as_flattened() };
                correct_mixed_edges(raster, &inks, &mut labels);
                for x in 0..16 {
                    assert_eq!(labels[at(x, 1)] == 1, !gap || !(4..12).contains(&x), "gap {gap}, turn {turn}, x {x}");
                }
            }
        }
    }

    #[test]
    fn a_short_ink_run_stops_a_long_mixed_edge_from_erasing_it() {
        let inks = [230, 130, 30].map(|value| [value, value, value, 255]);
        let mut labels = [0; 24 * 4];
        let mut pixels = [inks[0]; 24 * 4];
        for x in 0..24 {
            let stripe = !(4..20).contains(&x);
            let line = (4..8).contains(&x);
            let levels = if stripe { [230, 180, 130, 130] } else if line { [230, 180, 80, 30] } else { [230, 130, 30, 30] };
            for (y, v) in levels.into_iter().enumerate() {
                let p = y * 24 + x;
                pixels[p] = [v, v, v, 255];
                labels[p] = if y == 0 { 0 } else if stripe || y == 1 { 1 } else { 2 };
            }
        }
        let raster = Raster { width: 24, height: 4, bgra: pixels.as_flattened() };
        correct_mixed_edges(raster, &inks, &mut labels);
        assert_eq!(&labels[28..32], &[1; 4]);
    }

    #[test]
    fn a_reversed_pair_needs_one_continuous_color_transition() {
        let inks = [[0, 100, 100, 255], [200, 100, 100, 255]];
        let trace = |samples: [u8; 4]| {
            let pixels = samples.map(|v| [v, 100, 100, 255]);
            let mut labels = [0, 1, 0, 1];
            correct_mixed_edges(Raster { width: 4, height: 1, bgra: pixels.as_flattened() }, &inks, &mut labels);
            labels
        };
        assert_eq!(trace([0, 40, 110, 200]), [0, 0, 1, 1]);
        assert_eq!(trace([0, 40, 90, 200]), [0, 0, 0, 1]);
        assert_eq!(trace([0, 160, 40, 200]), [0, 1, 0, 1]);
        assert_eq!(trace([60, 40, 110, 200]), [0, 1, 0, 1]);
        assert_eq!(trace([200, 140, 80, 0]), [0, 1, 0, 1]);
    }

    #[test]
    fn a_real_line_can_continue_where_a_blurred_edge_ends() {
        let inks = [[0, 0, 0, 255], [200, 0, 0, 255]];
        // All rows have the same two middle labels. Only the last row
        // has a real line where the measured colors reverse too.
        let pixels = [0, 60, 140, 200, 0, 60, 140, 200, 0, 60, 140, 200, 0, 180, 20, 0]
            .map(|v| [v, 0, 0, 255]);
        let mut labels = [0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 0];
        let r = Raster { width: 4, height: 4, bgra: pixels.as_flattened() };
        correct_mixed_edges(r, &inks, &mut labels);
        assert_eq!(labels, [0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1, 0, 1, 0, 0]);
    }

    #[test]
    fn a_reversed_edge_is_corrected_across_its_full_width() {
        let inks = [[0, 0, 0, 255], [200, 0, 0, 255], [0, 200, 0, 255]];
        let pixels = [0, 5, 65, 75, 135, 125, 200, 195].map(|v| [v, 0, 0, 255]);
        let raster = Raster { width: 2, height: 4, bgra: pixels.as_flattened() };
        // Only the left column crosses three times. Fixing it alone
        // leaves an isolated fleck on the right where the strip widens.
        let mut labels = [0, 1, 1, 1, 0, 0, 1, 1];
        correct_mixed_edges(raster, &inks, &mut labels);
        assert_eq!(labels, [0, 0, 0, 0, 1, 1, 1, 1]);
        let junction = [0, 2, 1, 1, 0, 0, 1, 1];
        let mut labels = junction;
        correct_mixed_edges(raster, &inks, &mut labels);
        assert_eq!(labels, junction);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn cancellation_after_proposal_reaches_caller() {
        let raster = Raster { width: 1, height: 2, bgra: &[255; 8] };
        let mut checkpoints = Vec::new();
        let cancelled = partition_pair(raster, raster, &mut |i, total| {
            checkpoints.push((i, total));
            if checkpoints.len() == 3 { Err("cancel".into()) } else { Ok(()) }
        });
        assert_eq!(cancelled.unwrap_err(), "cancel");
        assert_eq!(checkpoints, [(0, 4), (1, 4), (1, 4)]);
    }

    #[test]
    fn quantized_plateau_rejects_texture_and_unsupported_regions() {
        let mut pixels = vec![128u8; 64 * 64 * 4];
        let labels = vec![0; 64 * 64];
        assert_eq!(quantized_plateau_regions(Raster { width: 64, height: 64, bgra: &pixels }, &labels, 8), [true]);
        pixels[4 * (32 * 64 + 32)] = 255;
        assert_eq!(quantized_plateau_regions(Raster { width: 64, height: 64, bgra: &pixels }, &labels, 8), [false]);
        for (index, pixel) in pixels.chunks_exact_mut(4).enumerate() {
            pixel[0] = 128 + (index % 2) as u8;
        }
        assert_eq!(quantized_plateau_regions(Raster { width: 64, height: 64, bgra: &pixels }, &labels, 8), [false]);
        let small_pixels = vec![128u8; 17 * 17 * 4];
        let small = Raster { width: 17, height: 17, bgra: &small_pixels };
        assert_eq!(quantized_plateau_regions(small, &vec![0; 17 * 17], 8), [false]);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn partition_pair(
    raster: Raster<'_>,
    proposal: Raster<'_>,
    progress: &mut impl FnMut(usize, usize) -> Result<(), String>,
) -> Result<(Vec<i32>, Result<Vec<i32>, String>), String> {
    use std::sync::mpsc::{sync_channel, TrySendError};

    // The sink stays on the caller. Coalesce checkpoints during the proposal,
    // then repeat its last progress value while waiting. Dropping the receiver
    // on either cancellation stops the worker at its next checkpoint.
    std::thread::scope(|scope| {
        let (tx, checkpoints) = sync_channel(1);
        let original = scope.spawn(move || crate::region_tree::partition(raster, &mut |_, _| {
            match tx.try_send(()) {
                Ok(()) | Err(TrySendError::Full(_)) => Ok(()),
                Err(TrySendError::Disconnected(_)) => Err(String::new()),
            }
        }));
        let mut last = (0, 0);
        let proposed = crate::region_tree::partition(proposal, &mut |i, total| {
            last = (i, total);
            progress(i, total)
        }).and_then(|labels| {
            for () in &checkpoints {
                progress(last.0, last.1)?;
            }
            Ok(labels)
        });
        drop(checkpoints);
        let labels = original.join().map_err(|_| "Segmentation worker panicked.".to_string());
        Ok((proposed?, labels?))
    })
}

fn plateau_partition(
    raster: Raster<'_>,
    pixels: &[u8],
    block_span: usize,
    progress: &mut impl FnMut(usize, usize) -> Result<(), String>,
) -> Result<Vec<i32>, String> {
    let proposal = Raster { bgra: pixels, ..raster };
    #[cfg(not(target_arch = "wasm32"))]
    let (proposed, speculative) = partition_pair(raster, proposal, progress)?;
    #[cfg(target_arch = "wasm32")]
    let proposed = crate::region_tree::partition(proposal, progress)?;
    let accepted = quantized_plateau_regions(raster, &proposed, block_span);
    if accepted.iter().all(|&value| value) {
        return Ok(proposed);
    }
    #[cfg(not(target_arch = "wasm32"))]
    let original = speculative?;
    #[cfg(target_arch = "wasm32")]
    let original = crate::region_tree::partition(raster, progress)?;
    if !proposed.iter().any(|&id| accepted[id as usize]) {
        return Ok(original);
    }
    let offset = original.iter().copied().max().unwrap_or(0) + 1;
    Ok(original.iter().zip(&proposed).map(|(&old, &new)| {
        if accepted[new as usize] { offset + new } else { old }
    }).collect())
}

pub(crate) fn segment_local(
    raster: Raster<'_>,
    parameters: &Value,
    suggestions: Option<&[f32]>,
    jpeg_partition: Option<&crate::jpeg_partition::PartitionProposal>,
    mut sink: Option<&mut ProgressSink<'_>>,
) -> Result<SegmentResult, String> {
    crate::region_data::read_raster_input(raster.width as i64, raster.height as i64, raster.bgra)
        .map_err(|err| err.0)?;
    let settings = settings(parameters)?;
    use crate::jpeg_partition::PartitionProposal;
    let mut last = 0;
    let mut partition_progress = |i,total| {
        last = counter(i,total);
        publish(&mut sink,3,1,last,ProgressUpdate::default())
    };
    let mut labels = match jpeg_partition {
        Some(PartitionProposal::Plateaus { pixels, block_span }) => {
            plateau_partition(raster, pixels, *block_span, &mut partition_progress)?
        }
        Some(PartitionProposal::Shading(noise)) => {
            crate::region_tree::partition_with_noise(raster, Some(noise), &mut partition_progress)?
        }
        None => crate::region_tree::partition(raster, &mut partition_progress)?,
    };
    let lines = crate::scene_paints::remove_mixtures(raster, &mut labels);
    let noise_limit = if let Some(PartitionProposal::Shading(noise)) = jpeg_partition {
        crate::scene_paints::jpeg_edges::resolve(raster, &mut labels, noise, |i| lines.contains_key(&i), || {
            publish(&mut sink,3,1,last,ProgressUpdate::default())
        })?;
        Some(noise.mean_variance + noise.variance)
    } else {
        None
    };
    let (colors, mut labels) = crate::scene_paints::fit(raster, &labels, &lines, suggestions, noise_limit);
    crate::scene_paints::join_corners(raster, &mut labels, &colors);
    let regions = RegionOptimizer::owned(raster, labels, settings.final_, 0, Some(colors.clone()));
    finish(regions, colors, settings.final_, &mut sink)
}

/// A one-pixel stripe can also be the mixed edge of a gap. The wider
/// stripe on both ends shows how the outer edge was sampled. Use that
/// profile to predict both a gap and a stripe one pixel wide.
fn stripe_opening(
    start: usize, length: usize, at: impl Fn(usize, usize) -> usize,
    labels: &[i32], inks: &[[u8; 4]], pixels: &[[u8; 4]],
) -> Option<(usize, i32)> {
    // Collect one block's worth of reference samples, half from each end.
    const SIDE: usize = 4;
    let column = |i| [0, 1, 2, 3].map(|j| labels[at(i, j)]);
    let [paper, band, fill, _] = column(start);
    if paper == band || paper == fill || start < SIDE { return None; }
    let end = (start..length).find(|&i| column(i) != [paper, band, fill, fill])?;
    if end - start < SIDE || end + SIDE > length { return None; }
    let sides = (start - SIDE..start).chain(end..end + SIDE);
    let mut wide = 0;
    for i in sides.clone() {
        let [a, b, c, d] = column(i);
        if [a, b, c] != [paper, band, band] { return None; }
        wide += usize::from(d == band);
    }
    if wide <= SIDE { return None; }

    let [outer, ink, inner] = [paper, band, fill].map(|i| inks[i as usize].map(f64::from));
    let dot = |a: [f64; 3], b: [f64; 3]| (0..3).map(|k| a[k] * b[k]).sum::<f64>();
    let edge = [0, 1, 2].map(|k| ink[k] - outer[k]);
    let rest = [0, 1, 2].map(|k| inner[k] - ink[k]);
    if dot(edge, rest) <= 0. { return None; }

    let coverage = [0, 1, 2].map(|j| {
        let reference = [0, 1, 2].map(|k| {
            sides.clone().map(|i| f64::from(pixels[at(i, j)][k])).sum::<f64>() / (2 * SIDE) as f64 - outer[k]
        });
        (dot(reference, edge) / dot(edge, edge)).clamp(0., 1.)
    });
    let mut closer = 0.;
    let mut gain = [0.; SIDE];
    for i in start..end {
        let mut previous = 0.;
        let mut score = 0.;
        for (j, current) in coverage.into_iter().enumerate() {
            let pixel = pixels[at(i, j)];
            for k in 0..3 {
                // A one-pixel stroke delays the transition from ink to fill by one row.
                let value = f64::from(pixel[k]);
                let delta = value - outer[k] - current * edge[k];
                score += (delta - previous * rest[k]).powi(2) - (delta - current * rest[k]).powi(2);
                if j == 1 { closer += (value - outer[k]).powi(2) - (value - inner[k]).powi(2); }
            }
            previous = current;
        }
        // A long gap must not outvote a real stroke at one end.
        gain[i % SIDE] = score;
        if i + 1 - start >= SIDE && gain.iter().sum::<f64>() <= 0. { return None; }
    }
    Some((end, if closer > 0. { fill } else { paper }))
}

/// Check straight runs where an edge has picked up a third ink or
/// crosses the same pair of inks three times (A B A B).
fn correct_mixed_edges(r: Raster<'_>, inks: &[[u8; 4]], labels: &mut [i32]) {
    let pixels = r.bgra.as_chunks::<4>().0;
    let mut changes = Vec::new();
    for (length, depth, along, across) in [(r.width, r.height, 1, r.width), (r.height, r.width, r.width, 1)] {
        for row in 0..depth.saturating_sub(3) {
            let at = |i: usize, j: usize| (row + j) * across + i * along;
            let pair = |i| (labels[at(i, 2)], labels[at(i, 1)]);
            let mut end = 0;
            while end < length {
                let start = end;
                let (a, b) = pair(start);
                end += 1;
                if a == b { continue; }
                if inks.len() >= 3 && start > 0 {
                    let (left, right) = pair(start - 1);
                    if left == right && (left == a || left == b) {
                        // Read from the unbroken side toward the narrowing stripe.
                        let cross = |i, j| at(i, if a == left { 3 - j } else { j });
                        if let Some((stop, label)) = stripe_opening(start, length, cross, labels, inks, pixels) {
                            changes.extend((start..stop).map(|i| (cross(i, 1), label)));
                        }
                    }
                }
                // A real line reverses the measured colors as well as the labels.
                // The difference of squared distances is linear in color.
                // Its sum has the same sign as the score of the mean color.
                let score = |i, j| {
                    let pixel = pixels[at(i, j)];
                    (0..3).map(|k| {
                        let p = i64::from(pixel[k]);
                        let u = i64::from(inks[a as usize][k]);
                        let v = i64::from(inks[b as usize][k]);
                        (p - u).pow(2) - (p - v).pow(2)
                    }).sum::<i64>()
                };
                // A long blurred edge must not outvote a real line at its end.
                let drawn = |i| score(i, 1) > 0 && score(i, 2) < 0;
                if drawn(start) { continue; }
                while end < length && pair(end) == (a, b) && !drawn(end) { end += 1; }
                let run = start..end;
                let outer = |i| [labels[at(i, 0)], labels[at(i, 3)]];
                if !run.clone().any(|i| outer(i) == [a, b])
                    || run.clone().any(|i| outer(i).into_iter().any(|c| c != a && c != b))
                {
                    continue;
                }
                let [w, x, y, z] = std::array::from_fn(|j| run.clone().map(|i| score(i, j)).sum::<i64>());
                if w <= x && x < y && y <= z && w < 0 && z > 0 {
                    let order = [a, if x < 0 { a } else { b }, if y > 0 { b } else { a }, b];
                    for (j, label) in order.into_iter().enumerate() {
                        for i in run.clone() {
                            let p = at(i, j);
                            if labels[p] != label { changes.push((p, label)); }
                        }
                    }
                }
            }
        }
    }
    // Both directions must see the same original labels.
    for (p, label) in changes { labels[p] = label; }
}

pub fn segment_with_moments(r:Raster<'_>,source:Raster<'_>,parameters:&mut Value,palette:Option<&[f32]>,sink:Option<&mut ProgressSink<'_>>)->Result<SegmentResult,String>{
    segment_regions(r, source, parameters, palette, PaintSelection::Configured, sink)
}

pub(crate) fn segment_regions(
    r: Raster<'_>, source: Raster<'_>, parameters: &mut Value, palette: Option<&[f32]>,
    selection: PaintSelection, mut sink: Option<&mut ProgressSink<'_>>,
) -> Result<SegmentResult, String> {
    crate::region_data::read_raster_input(r.width as i64,r.height as i64,r.bgra).map_err(|e|e.0)?;
    let s=settings(parameters)?;
    if let Some(palette)=palette{validate_palette(palette)?;}
    match parameters["Shared::is_anti_aliased"].as_f64(){Some(0.0)|Some(1.0)=>{},_=>return Err("Shared::is_anti_aliased must be 0 or 1.".into())}
    if s.antialias{
        let mut initial=run_base(r,&s,false,parameters,&mut sink)?.0;
        let optimized=crate::subpixel::segment_with_paints(r,source,&initial.labels(),parameters,palette,selection,&mut sink)?;
        let (colors,mut indices)=crate::subpixel::transfer_subpixel_palette(&optimized,palette);
        if let Some(palette) = palette {
            let entries: Vec<[u8;4]> = palette.as_chunks::<4>().0.iter()
                .map(|c| std::array::from_fn(|i| (c[i]*255.).round() as u8)).collect();
            let pixels = r.bgra.as_chunks::<4>().0;
            // Merging can remove a boundary before projection. Retain exact labels
            // when the fixed palette represents every source pixel without blending.
            if pixels.iter().all(|px| entries.contains(px)) {
                for (label, px) in indices.iter_mut().zip(pixels) {
                    if entries[*label as usize] != *px {
                        *label = entries.iter().position(|c| c == px).unwrap() as i32;
                    }
                }
            } else if selection == PaintSelection::JpegPlateaus {
                optimized.close_stripe_breaks(r, palette, &mut indices);
                correct_mixed_edges(r, &entries, &mut indices);
            }
        }
        let optimizer=RegionOptimizer::owned(r,indices,s.final_,s.minimum,Some(colors.clone()));optimizer.publish(&mut sink,4,-2,0,Some(&colors))?;return finish(optimizer,colors,s.final_,&mut sink);
    }
    if let Some(colors)=palette{
        let mut labels=vec![0;r.width*r.height];crate::palette::assign_indices(r.bgra,colors,&mut labels);
        publish(&mut sink,2,0,0,ProgressUpdate{indices:Some(&labels),..Default::default()})?;
        if sink.is_some(){RegionOptimizer::owned(r,labels.clone(),s.final_,s.minimum,Some(colors.to_vec())).publish(&mut sink,2,1,0,None)?;}
        publish(&mut sink,2,2,0,ProgressUpdate{indices:Some(&labels),..Default::default()})?;
        repair_diagonal_map(r.width,r.height,r.bgra,&mut labels);publish(&mut sink,2,3,0,ProgressUpdate{indices:Some(&labels),..Default::default()})?;publish(&mut sink,2,4,0,ProgressUpdate::default())?;
        return finish(RegionOptimizer::owned(r,labels,s.final_,s.minimum,Some(colors.to_vec())),colors.to_vec(),s.final_,&mut sink);
    }
    let (mut optimizer,lambda)=run_base(r,&s,s.diagonal,parameters,&mut sink)?;
    if s.diagonal&&sink.is_some(){for region in (0..optimizer.region_count()).step_by(4){optimizer.publish(&mut sink,3,4,counter(region,optimizer.region_count().saturating_sub(1)),None)?;}}
    let colors=optimizer.project_palette(s.diagonal)?;finish(optimizer,colors,lambda,&mut sink)
}
pub fn segment(r:Raster<'_>,parameters:&Value,palette:Option<&[f32]>)->Result<SegmentResult,String>{segment_with_moments(r,r,&mut parameters.clone(),palette,None)}
pub fn segment_unweighted(r:Raster<'_>,parameters:&Value,palette:Option<&[f32]>)->Result<SegmentResult,String>{if parameters["Shared::is_anti_aliased"].as_f64()!=Some(0.0){return Err("segmentUnweighted requires anti-aliasing disabled.".into());}segment(r,parameters,palette)}
