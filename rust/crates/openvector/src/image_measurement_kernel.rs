//! Port of `src/image-measurement-kernel.mjs`: pixel clipping of contour
//! polygons, the image energy and its raw gradient.
use crate::arctangent::{contour_angle_step, direction_estimate};
use crate::pixel_input::InputError;
use std::collections::BTreeSet;
use std::f64::consts::PI;

const BYTE_SCALE: f32 = 1.0 / 255.0;
const NONE: usize = usize::MAX;

/// Numeric fields from original model+0x78 through model+0xf7. Identifiers
/// and double areas overlap the count/background words when enough fragments
/// arrive; one byte record preserves those writes.
#[derive(Debug, Clone)]
pub struct PixelFragmentScratch { bytes: [u8; 0x80] }

impl Default for PixelFragmentScratch { fn default() -> Self { Self::new() } }

impl PixelFragmentScratch {
    pub fn new() -> Self { PixelFragmentScratch { bytes: [0; 0x80] } }
    fn i32_at(&self, offset: usize) -> i32 { i32::from_le_bytes(self.bytes[offset..offset + 4].try_into().unwrap()) }
    fn set_i32(&mut self, offset: usize, value: i32) { self.bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes()); }
    pub fn count(&self) -> i32 { self.i32_at(0x78) }
    pub fn set_count(&mut self, value: i32) { self.set_i32(0x78, value) }
    pub fn background(&self) -> i32 { self.i32_at(0x7c) }
    pub fn set_background(&mut self, value: i32) { self.set_i32(0x7c, value) }
    fn offset(index: i32, base: usize, size: usize) -> Result<usize, InputError> {
        if index < 0 || index as usize >= (0x80 - base) / size {
            return Err(InputError("Image fragment scratch access exceeds the original 128-byte record.".into()));
        }
        Ok(base + index as usize * size)
    }
    pub fn identifier(&self, index: i32) -> Result<i32, InputError> {
        Ok(self.i32_at(Self::offset(index, 0, 4)?))
    }
    pub fn write_identifier(&mut self, index: i32, value: i32) -> Result<(), InputError> {
        self.set_i32(Self::offset(index, 0, 4)?, value);
        Ok(())
    }
    pub fn area(&self, index: i32) -> Result<f64, InputError> {
        let o = Self::offset(index, 0x28, 8)?;
        Ok(f64::from_le_bytes(self.bytes[o..o + 8].try_into().unwrap()))
    }
    pub fn write_area(&mut self, index: i32, value: f64) -> Result<(), InputError> {
        let o = Self::offset(index, 0x28, 8)?;
        self.bytes[o..o + 8].copy_from_slice(&value.to_le_bytes());
        Ok(())
    }
    pub fn find(&self, identifier: i32) -> Result<i32, InputError> {
        for index in 0..self.count() {
            if self.identifier(index)? == identifier { return Ok(index); }
        }
        Ok(-1)
    }
}

#[derive(Debug, Clone)]
pub struct KernelRegion { pub pixel_count: i32, pub contour: Vec<usize>, pub parent: i32, pub color: [f32; 4] }

#[derive(Debug, Clone, Copy)]
struct Record { flags: i32, sample: i32, region: usize, x: f64, y: f64, perimeter: f32, turn: f32, next: usize }

#[derive(Debug, Clone, Copy)]
struct List { head: usize, tail: usize }

/// One evaluated state: energy, gradient, cached colors, flags and records
/// `[flags, sample, region, x, y, perimeter, turn]` per pixel.
#[derive(Debug, Clone, PartialEq)]
pub struct Measurement { pub energy: f64, pub gradient: Vec<f64>, pub colors: Vec<f32>, pub flags: Vec<u8>, pub pixels: Vec<Vec<[f64; 7]>> }

/// Persistent prepared measurement state (`registerImageKernel`).
#[derive(Debug, Clone)]
pub struct ImageKernel {
    pub node_count: usize,
    pub width: usize,
    pub height: usize,
    pub regions: Vec<KernelRegion>,
    bgra: Vec<u8>,
    colors: Vec<f32>,
    flags: Vec<u8>,
    invalid: BTreeSet<usize>,
    scratch: PixelFragmentScratch,
    records: Vec<Record>,
    lists: Vec<List>,
    backgrounds: Vec<i32>,
    pixel_energies: Vec<f64>,
    touched_pixels: Vec<usize>,
    touched_words: Vec<u64>,
    trace_positions: Vec<u64>,
    trace_invalid: BTreeSet<usize>,
    rejected_heads: Vec<(usize,usize)>,
    nodes_per_part: usize,
    tile_owners: Vec<u64>,
    #[cfg(not(target_arch = "wasm32"))]
    contour_turns: Vec<(Vec<f32>, bool)>,
    #[cfg(not(target_arch = "wasm32"))]
    gradient_pixels: Vec<Vec<usize>>,
    energy: f64,
}

fn fr(v: f64) -> f64 { v as f32 as f64 }

fn edge_delta(positions: &[f64], contour: &[usize], sample: usize) -> (f64, f64) {
    let first = contour[sample] * 2;
    let next = if sample + 1 == contour.len() { 0 } else { sample + 1 };
    let last = contour[next] * 2;
    (
        positions[last + 1] - positions[first + 1],
        positions[last] - positions[first],
    )
}

fn wrap_turn(d: f64) -> f64 {
    if d > PI {
        d - 2.0 * PI
    } else if d < -PI {
        d + 2.0 * PI
    } else {
        d
    }
}

fn exact_turn(
    positions: &[f64],
    contour: &[usize],
    start: usize,
    end: usize,
    mut previous: f64,
    mut turn: f64,
) -> (f64, f64) {
    for i in start + 1..=end {
        let (y, x) = edge_delta(positions, contour, if i == contour.len() { 0 } else { i });
        let step = contour_angle_step(y, x, previous);
        turn += wrap_turn(step.difference);
        previous = step.angle;
    }
    (previous, turn)
}

const TILE_SIDE: usize = 16;
const TURN_TOLERANCE: f64 = 0.001;

fn tile_index(row: usize, column: usize, tile_columns: usize) -> usize {
    (row / TILE_SIDE) * tile_columns + column / TILE_SIDE
}
#[cfg(not(target_arch = "wasm32"))]
const NODES_PER_WORKER: usize = 4096;

struct EdgeWriter<'a> {
    width: usize,
    height: usize,
    records: &'a mut Vec<Record>,
    lists: &'a mut [List],
    touched_words: &'a mut [u64],
    tile_columns: usize,
    tile_owners: &'a mut [u64],
    nodes_per_part: usize,
    edge_owners: u64,
}

impl EdgeWriter<'_> {
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn append<const PARTITIONED: bool>(&mut self, column: f64, row: f64, region: usize, sample: usize, flags: i32, x: f64, y: f64, turn: f64) {
        if column < 0.0 || row < 0.0 || column >= self.width as f64 || row >= self.height as f64 { return; }
        let mut perimeter = -1.0;
        if flags & 1 != 0 {
            perimeter = if flags & 0x100 == 0 {
                if y == row { fr(x - column) } else { fr(3.0 - (x - column)) }
            } else if x == column { fr(4.0 - (y - row)) } else { fr((y - row) + 1.0) };
        }
        let id = self.records.len();
        self.records.push(Record { flags, sample: sample as i32, region, x: fr(x), y: fr(y), perimeter: perimeter as f32, turn: turn as f32, next: NONE });
        let pixel = row as usize * self.width + column as usize;
        if PARTITIONED {
            let tile = tile_index(row as usize, column as usize, self.tile_columns);
            self.tile_owners[tile] |= self.edge_owners;
        }
        let list = &mut self.lists[pixel];
        // Track each pixel once per evaluation, even if clipping later removes its head.
        if list.tail == NONE { self.touched_words[pixel/64] |= 1 << (pixel%64); }
        if list.tail != NONE { self.records[list.tail].next = id; } else { list.head = id; }
        list.tail = id;
    }

    fn trace_edge<const PARTITIONED: bool>(&mut self, positions: &[f64], contour: &[usize], region: usize, sample: usize, turn: f64) {
        let first = contour[sample] * 2;
        let last = contour[if sample+1==contour.len(){0}else{sample+1}] * 2;
        if PARTITIONED {
            // A record exactly at the far endpoint can refer to the following edge.
            let third = contour[(sample + 2) % contour.len()];
            self.edge_owners = (1 << (contour[sample] / self.nodes_per_part))
                | (1 << (last / 2 / self.nodes_per_part)) | (1 << (third / self.nodes_per_part));
        }
        let (x0, y0, x1, y1) = (positions[first], positions[first + 1], positions[last], positions[last + 1]);
        let (dx, dy) = (x1 - x0, y1 - y0);
        let (mut grid_x, mut grid_y) = (x0.floor(), y0.floor());
        let (mut column, mut row) = (grid_x, grid_y);
        let mut flags;
        if x0 == grid_x || y0 == grid_y {
            if x0 == grid_x {
                column += if dx < 0.0 { -1.0 } else { 0.0 };
                if y0 == grid_y { row += if dy < 0.0 { -1.0 } else { 0.0 }; flags = 0x187; } else { flags = 0x105; }
            } else { row += if dy < 0.0 { -1.0 } else { 0.0 }; flags = 0x85; }
        } else { flags = 4; }
        self.append::<PARTITIONED>(column, row, region, sample, flags, x0, y0, turn);
        let (mut cx, mut cy) = (x0, y0);
        loop {
            let (mut fx, mut fy) = (2.0, 2.0);
            if dx > 0.0 { grid_x = cx.floor() + 1.0; fx = (grid_x - x0) / dx; }
            else if dx < 0.0 { grid_x = cx.ceil() - 1.0; fx = (grid_x - x0) / dx; }
            if dy > 0.0 { grid_y = cy.floor() + 1.0; fy = (grid_y - y0) / dy; }
            else if dy < 0.0 { grid_y = cy.ceil() - 1.0; fy = (grid_y - y0) / dy; }
            if fx >= 1.0 && fy >= 1.0 { break; }
            let (mut ox, oy);
            if fy <= fx { ox = 0.0; oy = -1.0; flags = 0x80; grid_x = fy * dx + x0; }
            else { ox = -1.0; oy = 0.0; flags = 0x100; grid_y = fx * dy + y0; }
            column = grid_x.trunc();
            row = grid_y.trunc();
            if grid_x == column && grid_y == row {
                self.append::<PARTITIONED>(column, row, region, sample, 0x183, grid_x, grid_y, turn);
                ox = column - 1.0;
                self.append::<PARTITIONED>(ox, row, region, sample, 0x183, grid_x, grid_y, turn);
                row -= 1.0;
                self.append::<PARTITIONED>(column, row, region, sample, 0x183, grid_x, grid_y, turn);
                flags = 0x183;
            } else {
                flags |= 1;
                self.append::<PARTITIONED>(column, row, region, sample, flags, grid_x, grid_y, turn);
                row += oy;
                ox += column;
            }
            self.append::<PARTITIONED>(ox, row, region, sample, flags, grid_x, grid_y, turn);
            cx = grid_x; cy = grid_y;
        }
        grid_x = x1.floor(); grid_y = y1.floor();
        if x1 == grid_x || y1 == grid_y {
            let ox = if dx <= 0.0 { 0.0 } else { -1.0 };
            let oy = if dy <= 0.0 { 0.0 } else { -1.0 };
            column = x1.trunc(); row = y1.trunc();
            if x1 == grid_x {
                if y1 == grid_y { self.append::<PARTITIONED>(column + ox, row + oy, region, sample, 0x197, x1, y1, turn); }
                else { self.append::<PARTITIONED>(column + ox, row, region, sample, 0x115, x1, y1, turn); }
            } else { self.append::<PARTITIONED>(column, row + oy, region, sample, 0x95, x1, y1, turn); }
        }
    }

}

fn trace_turns(positions: &[f64], contour: &[usize], mut emit: impl FnMut(usize, f64)) -> bool {
    let n = contour.len();
    let (y, x) = edge_delta(positions, contour, 0);
    let first_angle = direction_estimate(y, x);
    let mut previous = first_angle;
    let (mut turn, mut error) = (0.0, 0.0);
    let mut checkpoint = (0, None, 0.0);
    emit(0, turn);
    for sample in 1..=n {
        let angle = if sample == n { first_angle } else {
            let (dy, dx) = edge_delta(positions, contour, sample);
            direction_estimate(dy, dx)
        };
        let d = angle - previous;
        turn += wrap_turn(d);
        previous = angle;
        // Two angle estimates, the register subtraction, wrapping and
        // adding to the running sum. The factor includes rounding of
        // the bounds themselves. Never guess a wrap or a float bin.
        error += 128.0 * f64::EPSILON * (1.0 + turn.abs());
        let lo = turn - error;
        let hi = turn + error;
        let wrap_clear = (d.abs() - PI).abs() > 64.0 * f64::EPSILON;
        let stable = if sample == n {
            hi < 2.0 * PI - TURN_TOLERANCE
                || lo > 2.0 * PI + TURN_TOLERANCE
                || (lo > 2.0 * PI - TURN_TOLERANCE && hi < 2.0 * PI + TURN_TOLERANCE)
        } else {
            (lo as f32).to_bits() == (hi as f32).to_bits()
        };
        if !wrap_clear || !stable || !turn.is_finite() {
            let (start, angle, sum) = checkpoint;
            (previous, turn) = exact_turn(
                positions,
                contour,
                start,
                sample,
                angle.unwrap_or_else(|| contour_angle_step(y, x, 0.0).angle),
                sum,
            );
            checkpoint = (sample, Some(previous), turn);
            error = 0.0;
        }
        if sample < n {
            emit(sample, turn);
        }
    }
    (turn - 2.0 * PI).abs() > TURN_TOLERANCE
}

impl ImageKernel {
    pub fn new(width: usize, height: usize, bgra: Vec<u8>, node_count: usize, regions: Vec<KernelRegion>, colors: Vec<f32>) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        let parts = if node_count >= 2 * NODES_PER_WORKER {
            (node_count / NODES_PER_WORKER).min(rayon::current_num_threads()).min(u64::BITS as usize)
        } else {
            1
        };
        #[cfg(target_arch = "wasm32")]
        let parts = 1;
        let tile_owners = if parts > 1 { vec![0; width.div_ceil(TILE_SIDE) * height.div_ceil(TILE_SIDE)] } else { Vec::new() };
        ImageKernel { nodes_per_part: node_count.div_ceil(parts).max(1), tile_owners,
            #[cfg(not(target_arch = "wasm32"))] contour_turns: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))] gradient_pixels: Vec::new(),
            node_count, width, height, regions, bgra, colors, flags: vec![0; width * height], invalid: BTreeSet::new(),
            scratch: PixelFragmentScratch::new(), records: Vec::new(), lists: Vec::new(), backgrounds: Vec::new(), pixel_energies: Vec::new(), touched_pixels: Vec::new(), touched_words: vec![0; (width*height).div_ceil(64)], trace_positions: Vec::new(), trace_invalid: BTreeSet::new(), rejected_heads: Vec::new(), energy: 0.0 }
    }

    fn insert_corner(&mut self, first: usize, following: usize, column: usize, row: usize, position: i64) -> usize {
        let corner = (position + 4) % 4;
        let id = self.records.len();
        let region = self.records[first].region;
        self.records.push(Record { flags: 0x18b, sample: -2, region,
            x: (column + (corner == 1 || corner == 2) as usize) as f64, y: (row + (corner == 2 || corner == 3) as usize) as f64,
            perimeter: corner as f32, turn: 0.0, next: following });
        self.records[first].next = id;
        id
    }

    fn connect_perimeter(&mut self, mut first: usize, following: usize, column: usize, row: usize) -> usize {
        let (f, g) = (self.records[first], self.records[following]);
        let mut turn = f64::from(g.turn) - f64::from(f.turn);
        if g.sample < f.sample { turn += 2.0 * PI; }
        if turn < 0.0 {
            let mut end = g.perimeter.floor() as i64;
            if f.perimeter < g.perimeter { end -= 4; }
            let mut corner = (f64::from(f.perimeter) - 5.0).trunc() as i64 + 4;
            while end < corner { first = self.insert_corner(first, following, column, row, corner); corner -= 1; }
        } else {
            let mut end = g.perimeter.ceil() as i64;
            if g.perimeter < f.perimeter { end += 4; }
            let mut corner = (f64::from(f.perimeter) + 1.0).trunc() as i64;
            while corner < end { first = self.insert_corner(first, following, column, row, corner); corner += 1; }
        }
        first
    }

    fn clip_pixel(&mut self, pixel: usize) {
        let (column, row) = (pixel % self.width, pixel / self.width);
        let mut head = self.lists[pixel].head;
        let mut current = head;
        let mut previous = NONE;
        while current != NONE {
            let start = current;
            let next = self.records[start].next;
            if next == NONE || self.records[next].region != self.records[start].region {
                if head == start { head = next; } else { self.records[previous].next = next; }
                previous = start;
                current = next;
                continue;
            }
            let region = self.records[current].region;
            let count = self.regions[region].contour.len() as i32;
            let mut last = current;
            loop {
                let following = self.records[last].next;
                if following == NONE || self.records[following].region != region { break; }
                let (l, f) = (self.records[last], self.records[following]);
                let common = f.flags & l.flags;
                if common & 1 != 0 && l.sample != f.sample && ((if l.sample+1==count {0} else {l.sample+1}) != f.sample || l.perimeter != f.perimeter)
                    && (common & 2 == 0 || (l.x != f.x && l.y != f.y)) {
                    last = self.connect_perimeter(last, following, column, row);
                }
                last = self.records[last].next;
            }
            let following_region = self.records[last].next;
            let (l, s) = (self.records[last], self.records[start]);
            if l.flags & s.flags & 1 != 0 && ((if l.sample+1==count {0} else {l.sample+1}) != s.sample || l.perimeter != s.perimeter) {
                last = self.connect_perimeter(last, start, column, row);
                self.records[last].next = following_region;
            }
            // Perimeter links are final now: a two-record run encloses no area.
            // Retain the original predecessor sequence even for consecutive
            // rejected runs. The public measurement snapshot exposes the links.
            if self.records[self.records[start].next].next == following_region {
                if head == start { head = following_region; } else { self.records[previous].next = following_region; }
            }
            previous = last;
            current = following_region;
        }
        self.lists[pixel].head = head;
    }

    fn trace_pixels(&mut self, positions: &[f64]) {
        self.records.clear();
        // Only touched lists can retain records from the previous evaluation.
        for &pixel in &self.touched_pixels {
            self.lists[pixel] = List { head: NONE, tail: NONE };
        }
        self.touched_pixels.clear();
        self.lists
            .resize(self.width * self.height, List { head: NONE, tail: NONE });
        #[cfg(not(target_arch = "wasm32"))]
        let partitioned = !self.tile_owners.is_empty();
        self.tile_owners.fill(0);
        let mut writer = EdgeWriter {
            width: self.width, height: self.height, lists: &mut self.lists, records: &mut self.records,
            touched_words: &mut self.touched_words, tile_columns: self.width.div_ceil(TILE_SIDE),
            tile_owners: &mut self.tile_owners, nodes_per_part: self.nodes_per_part, edge_owners: 0,
        };
        #[cfg(not(target_arch = "wasm32"))]
        if partitioned && self.regions.len() > 1 {
            use rayon::prelude::*;
            self.contour_turns.resize_with(self.regions.len(), Default::default);
            self.contour_turns.par_iter_mut().zip(&self.regions).for_each(|((turns, invalid), region)| {
                turns.clear();
                *invalid = trace_turns(positions, &region.contour, |_, turn| turns.push(turn as f32));
            });
        }
        for (id, region) in self.regions.iter().enumerate() {
            #[cfg(not(target_arch = "wasm32"))]
            if partitioned {
                if self.regions.len() == 1 {
                    if trace_turns(positions, &region.contour, |sample, turn| {
                        writer.trace_edge::<true>(positions, &region.contour, id, sample, turn);
                    }) { self.invalid.insert(id); }
                    continue;
                }
                let (turns, invalid) = &self.contour_turns[id];
                for (sample, &turn) in turns.iter().enumerate() {
                    writer.trace_edge::<true>(positions, &region.contour, id, sample, f64::from(turn));
                }
                if *invalid { self.invalid.insert(id); }
                continue;
            }
            if trace_turns(positions, &region.contour, |sample, turn| {
                writer.trace_edge::<false>(positions, &region.contour, id, sample, turn);
            }) { self.invalid.insert(id); }
        }
        // Keep clipping and gradient additions in the original row-major order.
        #[cfg(not(target_arch = "wasm32"))]
        if partitioned {
            self.gradient_pixels.resize_with(self.node_count.div_ceil(self.nodes_per_part), Vec::new);
            self.gradient_pixels.iter_mut().for_each(Vec::clear);
        }
        for (word, mask) in self.touched_words.iter_mut().enumerate() {
            let mut bits = std::mem::take(mask);
            while bits != 0 {
                let pixel = word * 64 + bits.trailing_zeros() as usize;
                self.touched_pixels.push(pixel);
                #[cfg(not(target_arch = "wasm32"))]
                if partitioned {
                    let tile = tile_index(pixel / self.width, pixel % self.width, self.width.div_ceil(TILE_SIDE));
                    let mut owners = self.tile_owners[tile];
                    while owners != 0 {
                        self.gradient_pixels[owners.trailing_zeros() as usize].push(pixel);
                        owners &= owners - 1;
                    }
                }
                bits &= bits - 1;
            }
        }
    }

    fn fragment_region(regions: &[KernelRegion], identifier: i32) -> Result<&KernelRegion, InputError> {
        regions.get(identifier as usize).ok_or_else(|| {
            InputError("Image fragment scratch identifies a region outside the prepared model.".into())
        })
    }

    fn color_pixel(&mut self, pixel: usize) -> Result<i32, InputError> {
        self.scratch.set_count(0);
        self.scratch.set_background(-1);
        let offset = pixel * 4;
        let pixel_color: &mut [f32;4] = (&mut self.colors[offset..offset+4]).try_into().unwrap();
        *pixel_color = [0.0;4];
        let mut total = 0.0f64;
        let mut negative = false;
        let mut current = self.lists[pixel].head;
        while current != NONE {
            let start = self.records[current];
            let mut twice = 0.0;
            loop {
                let n = self.records[current].next;
                if n == NONE || self.records[n].region != start.region { break; }
                let (c, f) = (self.records[current], self.records[n]);
                twice = (f.y * c.x - c.y * f.x) + twice;
                current = n;
            }
            let c = self.records[current];
            let area = ((start.y * c.x - c.y * start.x) + twice) * 0.5;
            total += area;
            let rounded = area as f32;
            let color = self.regions[start.region].color;
            for ch in 0..4 { pixel_color[ch] += rounded * color[ch]; }
            self.scratch.write_identifier(self.scratch.count(), start.region as i32)?;
            self.scratch.write_area(self.scratch.count(), area)?;
            if area < 0.0 {
                self.flags[pixel] |= 1;
                if self.regions[start.region].contour.len() > 4 { negative = true; }
            }
            self.scratch.set_count(self.scratch.count().wrapping_add(1));
            current = self.records[current].next;
        }
        let original = self.scratch.count();
        if !negative && (total - 1.0).abs() > 0.001 {
            for index in 0..original {
                let parent = Self::fragment_region(&self.regions,self.scratch.identifier(index)?)?.parent;
                if parent >= 0 && self.scratch.find(parent)? < 0 && self.scratch.background() < 0 { self.scratch.set_background(parent); }
            }
            let background = self.scratch.background();
            if background >= 0 {
                total += 1.0;
                let color = Self::fragment_region(&self.regions,background)?.color;
                for ch in 0..4 { pixel_color[ch] += color[ch]; }
                self.scratch.write_identifier(self.scratch.count(), background)?;
                self.scratch.write_area(self.scratch.count(), 1.0)?;
                self.scratch.set_count(self.scratch.count().wrapping_add(1));
            }
            for index in 0..original {
                let parent = Self::fragment_region(&self.regions,self.scratch.identifier(index)?)?.parent;
                let parent_index = self.scratch.find(parent)?;
                let color_region = if parent_index >= 0 { parent } else if parent < 0 { self.scratch.background() } else { -1 };
                if color_region >= 0 {
                    let rounded = self.scratch.area(index)? as f32;
                    let color = Self::fragment_region(&self.regions,color_region)?.color;
                    for ch in 0..4 { pixel_color[ch] -= color[ch] * rounded; }
                    if parent_index >= 0 {
                        let v = self.scratch.area(parent_index)? - self.scratch.area(index)?;
                        self.scratch.write_area(parent_index, v)?;
                    } else {
                        let count = self.scratch.count();
                        let v = self.scratch.area(count)? - self.scratch.area(index)?;
                        self.scratch.write_area(count, v)?;
                    }
                    total -= self.scratch.area(index)?;
                }
            }
            for index in 0..self.scratch.count() {
                if self.scratch.area(index)? < 0.0 { negative = true; break; }
            }
        }
        if negative || (total - 1.0).abs() > 0.001 {
            for index in 0..self.scratch.count() { self.invalid.insert(self.scratch.identifier(index)? as usize); }
            if !negative { self.flags[pixel] |= 2; }
            self.lists[pixel].head = NONE;
            for ch in 0..4 { pixel_color[ch] = self.bgra[offset + ch] as f32 * BYTE_SCALE; }
        }
        Ok(self.scratch.background())
    }

    fn residuals(&self, offset: usize) -> [f32; 4] {
        std::array::from_fn(|ch| self.colors[offset + ch] - self.bgra[offset + ch] as f32 * BYTE_SCALE)
    }

    fn pixel_energy(&self, pixel: usize) -> f64 {
        let [b, g, r, a] = self.residuals(pixel * 4).map(|v| v as f64);
        ((b * b + g * g) + r * r) + a * a
    }

    pub fn energy(&mut self, positions: &[f64]) -> Result<f64, InputError> {
        self.trace_positions.clear();
        self.evaluate_energy(positions, false)
    }

    pub(crate) fn forget_trace(&mut self) {
        self.trace_positions.clear();
    }

    pub(crate) fn smoothing_energy(&mut self, positions: &[f64]) -> Result<f64, InputError> {
        self.evaluate_energy(positions, true)
    }

    fn evaluate_energy(&mut self, positions: &[f64], reuse: bool) -> Result<f64, InputError> {
        self.invalid.clear();
        let cached = reuse
            && !self.trace_positions.is_empty()
            && self
                .trace_positions
                .iter()
                .copied()
                .eq(positions.iter().map(|v| v.to_bits()));
        if cached {
            // A rejected or zero line-search step can revisit the same geometry.
            // Restore the inputs to coloring, including heads it pruned and
            // contour failures consumed by repair. Replay all scratch writes.
            self.invalid.clone_from(&self.trace_invalid);
            for &(pixel, head) in &self.rejected_heads {
                self.lists[pixel].head = head;
            }
        } else {
            self.trace_pixels(positions);
            if reuse {
                self.trace_positions.clear();
                self.trace_positions.extend(positions.iter().map(|v| v.to_bits()));
                self.trace_invalid.clone_from(&self.invalid);
            }
        }
        self.rejected_heads.clear();
        self.backgrounds.resize(self.lists.len(), -1);
        for &pixel in &self.touched_pixels {
            self.backgrounds[pixel] = -1;
        }
        if self.pixel_energies.len() != self.lists.len() {
            self.pixel_energies = (0..self.lists.len()).map(|pixel| self.pixel_energy(pixel)).collect();
        }
        // trace_pixels sorts touched pixels into the original row-major order.
        for i in 0..self.touched_pixels.len() {
            let pixel = self.touched_pixels[i];
            if !cached {
                self.clip_pixel(pixel);
            }
            let head = self.lists[pixel].head;
            if head == NONE {
                continue;
            }
            let background = self.color_pixel(pixel);
            if reuse && self.lists[pixel].head == NONE {
                self.rejected_heads.push((pixel, head));
            }
            // color_pixel may change colors before failing.
            self.pixel_energies[pixel] = self.pixel_energy(pixel);
            self.backgrounds[pixel] = match background {
                Ok(id) => id,
                Err(error) => {
                    // The measurement API exposes the clipped lists even on a
                    // coloring fault. Finish clipping without coloring later pixels.
                    if !cached {
                        for j in i + 1..self.touched_pixels.len() {
                            self.clip_pixel(self.touched_pixels[j]);
                        }
                    }
                    return Err(error);
                }
            };
        }
        let energy = self.pixel_energies.iter().fold(0.0, |sum, &pixel| pixel + sum) * 0.5;
        self.energy = energy;
        Ok(energy)
    }

    pub fn add_gradient(&self, gradient: &mut [f64], positions: &[f64]) {
        let (gradient, _) = gradient.as_chunks_mut::<2>();
        let (positions, _) = positions.as_chunks::<2>();
        #[cfg(not(target_arch = "wasm32"))]
        if !self.tile_owners.is_empty() && gradient.len() >= self.node_count {
            use rayon::prelude::*;
            gradient[..self.node_count].par_chunks_mut(self.nodes_per_part)
                .zip(&self.gradient_pixels).enumerate().for_each(|(part, (nodes, pixels))| {
                    self.add_gradient_range::<true>(nodes, positions, part * self.nodes_per_part, pixels);
                });
            return;
        }
        self.add_gradient_range::<false>(gradient, positions, 0, &self.touched_pixels);
    }

    // Each worker owns its output nodes and visits their contributing pixels in
    // raster order. A tile can belong to several workers at a shared boundary.
    fn add_gradient_range<const PARTITIONED: bool>(&self, gradient: &mut [[f64; 2]], positions: &[[f64; 2]], offset: usize, pixels: &[usize]) {
        for &pixel in pixels {
            let head = self.lists[pixel].head;
            if head == NONE {
                continue;
            }
            let res = self.residuals(pixel * 4).map(f64::from);
            let mut current = head;
            while current != NONE {
                let start = &self.records[current];
                let region = &self.regions[start.region];
                let mut c = region.color;
                if self.backgrounds[pixel] >= 0 && region.parent >= 0 {
                    let parent = self.regions[region.parent as usize].color;
                    for ch in 0..4 {
                        c[ch] -= parent[ch];
                    }
                }
                let [b, g, r, a] = res;
                let factor = (((b * c[0] as f64 + g * c[1] as f64) + r * c[2] as f64) + a * c[3] as f64) * 0.5;
                let contour = &region.contour;
                // The first vertex gets its forward contribution now and its
                // closing contribution last. Interior vertices can do both at once.
                let mut prev = start;
                current = start.next;
                if current != NONE && self.records[current].region == start.region {
                    add_vertex_gradient::<false, true, PARTITIONED>(
                        gradient, offset,
                        positions,
                        contour,
                        [start, start, &self.records[current]],
                        factor,
                    );
                    loop {
                        let vertex = &self.records[current];
                        current = vertex.next;
                        let closing = current == NONE || self.records[current].region != start.region;
                        let next = if closing { start } else { &self.records[current] };
                        add_vertex_gradient::<true, true, PARTITIONED>(
                            gradient, offset, positions, contour, [prev, vertex, next], factor,
                        );
                        prev = vertex;
                        if closing {
                            break;
                        }
                    }
                } else {
                    add_vertex_gradient::<false, true, PARTITIONED>(gradient, offset, positions, contour, [start, start, start], factor);
                }
                add_vertex_gradient::<true, false, PARTITIONED>(gradient, offset, positions, contour, [prev, start, start], factor);
            }
        }
    }

    pub fn invalid_regions(&self) -> Vec<i32> { self.invalid.iter().map(|&r| r as i32).collect() }

    pub fn take_invalid_regions(&mut self) -> Vec<i32> {
        let ids = self.invalid_regions();
        self.invalid.clear();
        ids
    }

    pub fn snapshot(&self, gradient: Vec<f64>) -> Measurement {
        let pixels = self.lists.iter().map(|list| {
            let mut out = Vec::new();
            let mut r = list.head;
            while r != NONE {
                let c = &self.records[r];
                out.push([c.flags as f64, c.sample as f64, c.region as f64, c.x, c.y, c.perimeter as f64, c.turn as f64]);
                r = c.next;
            }
            out
        }).collect();
        Measurement { energy: self.energy, gradient, colors: self.colors.clone(), flags: self.flags.clone(), pixels }
    }
}

#[inline]
fn add_vertex_gradient<const PREV: bool, const NEXT: bool, const PARTITIONED: bool>(
    gradient: &mut [[f64; 2]],
    node_offset: usize,
    positions: &[[f64; 2]],
    contour: &[usize],
    [prev, record, next_vertex]: [&Record; 3],
    factor: f64,
) {
    if record.sample < 0 {
        return;
    }
    let n = contour.len();
    let next = |i| if i + 1 == n { 0 } else { i + 1 };
    let sample = if record.flags & 0x10 != 0 {
        next(record.sample as usize)
    } else {
        record.sample as usize
    };
    let first = contour[sample];
    let last = contour[next(sample)];
    if record.flags & 1 == 0 {
        let index = first.wrapping_sub(node_offset);
        if PARTITIONED && index >= gradient.len() { return; }
        let g = &mut gradient[index];
        if PREV {
            g[0] += -prev.y * factor;
            g[1] += prev.x * factor;
        }
        if NEXT {
            g[0] += next_vertex.y * factor;
            g[1] += -next_vertex.x * factor;
        }
        return;
    }
    let local_first = first.wrapping_sub(node_offset);
    let local_last = last.wrapping_sub(node_offset);
    if PARTITIONED && local_first >= gradient.len() && local_last >= gradient.len() { return; }
    let ([x0, y0], [x1, y1]) = (positions[first], positions[last]);
    let fixed_x = (record.flags & 0x80 == 0 && x0 != x1) || y0 == y1;
    let (offset, run, rise, incoming, outgoing) = if fixed_x {
        (record.x - x1, x0 - x1, y0 - y1, prev.x, -next_vertex.x)
    } else {
        (record.y - y1, y0 - y1, x0 - x1, -prev.y, next_vertex.y)
    };
    let fraction = offset / run;
    let slope = rise / run;
    let first_fixed = -(slope * fraction);
    let last_variable = 1.0 - fraction;
    let last_fixed = -(last_variable * slope);
    let (a, b) = if fixed_x {
        ([first_fixed, fraction], [last_fixed, last_variable])
    } else {
        ([fraction, first_fixed], [last_variable, last_fixed])
    };
    // A vertex receives its incoming contribution before its outgoing one.
    // Keep both endpoint updates in that order, even when node IDs coincide.
    for (enabled, multiplier) in [(PREV, incoming), (NEXT, outgoing)] {
        if !enabled { continue; }
        for (node, weights) in [(local_first, a), (local_last, b)] {
            if !PARTITIONED || node < gradient.len() {
                for ch in 0..2 {
                    gradient[node][ch] += weights[ch] * multiplier * factor;
                }
            }
        }
    }
}

#[cfg(test)]
mod turn_tests {
    use super::*;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn partitioned_tiles_preserve_shared_endpoint_updates_and_cached_traces() {
        let positions = [2., 2., 40., 2., 40., 29., 16., 31., 2., 29., 47., 17.];
        let regions = [vec![0, 1, 2, 3, 4], vec![1, 5, 2]].into_iter().enumerate()
            .map(|(i, contour)| KernelRegion { pixel_count: 1, contour, parent: -1,
                color: [0.25, 0.5, i as f32, 1.] }).collect();
        let mut serial = ImageKernel::new(48, 32, vec![73; 48 * 32 * 4], 6, regions, vec![0.; 48 * 32 * 4]);
        let mut threaded = serial.clone();
        threaded.nodes_per_part = 2;
        threaded.tile_owners = vec![0; 6];
        for shift in [0., 0.25, 0.25, -1.] {
            let points = positions.map(|v| v + shift);
            assert_eq!(serial.smoothing_energy(&points).unwrap().to_bits(), threaded.smoothing_energy(&points).unwrap().to_bits());
            let mut expected = vec![3.75; 16];
            let mut actual = expected.clone();
            serial.add_gradient(&mut expected, &points);
            threaded.add_gradient(&mut actual, &points);
            assert_eq!(expected.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), actual.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
            assert_ne!(expected, vec![3.75; 16]);
            assert_eq!(serial.snapshot(expected), threaded.snapshot(actual));
            assert_eq!(serial.take_invalid_regions(), threaded.take_invalid_regions());
        }
    }

    #[test]
    fn stored_turns_match_the_extended_register_and_cache_replays_coloring() {
        let mut seed = 71u64;
        let mut random = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 11) as f64 * 2f64.powi(-53)
        };
        for case in 0..256 {
            let n = 4 + case % 29;
            let mut p = Vec::new();
            for j in 0..n {
                let a = std::f64::consts::TAU * j as f64 / n as f64;
                let r = 2.0 + random() * 5.0;
                let v = [8.0 + r * a.cos(), 8.0 + r * a.sin()];
                p.extend(if case % 3 == 0 { v.map(f64::round) } else { v });
            }
            if case % 5 == 0 {
                p[2] = p[0];
                p[3] = p[1];
            }
            let contour: Vec<_> = (0..n).collect();
            let region = KernelRegion {
                pixel_count: 1,
                contour: contour.clone(),
                parent: -1,
                color: [0.25, 0.5, 0.75, 1.0],
            };
            let mut kernel = ImageKernel::new(16, 16, vec![0; 1024], n, vec![region], vec![0.; 1024]);
            kernel.trace_pixels(&p);
            let (y, x) = edge_delta(&p, &contour, 0);
            let mut angle = contour_angle_step(y, x, 0.0).angle;
            let mut turn = 0.;
            let mut expected = vec![0.0f32];
            for sample in 1..=n {
                (angle, turn) = exact_turn(&p, &contour, sample - 1, sample, angle, turn);
                expected.push(turn as f32);
            }
            for rec in &kernel.records {
                assert_eq!(
                    rec.turn.to_bits(),
                    expected[rec.sample as usize].to_bits(),
                    "case {case}"
                );
            }
            assert_eq!(kernel.invalid.contains(&0), (turn - 2.0 * PI).abs() > 0.001);
            let mut reference = kernel.clone();
            for shift in [0., 0., 0.125, 0.125, -0.0625, 0., 0.] {
                let pos: Vec<_> = p.iter().map(|x| x + shift).collect();
                let a = kernel.smoothing_energy(&pos);
                let b = reference.energy(&pos);
                assert_eq!(a.unwrap().to_bits(), b.unwrap().to_bits());
                assert_eq!(kernel.take_invalid_regions(), reference.take_invalid_regions());
                assert_eq!(kernel.scratch.bytes, reference.scratch.bytes);
                assert_eq!(kernel.snapshot(vec![]), reference.snapshot(vec![]));
            }
        }
    }
}
