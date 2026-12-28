use crate::contour_fitting::{Cubic, FittedEdge, FittedGeometry};

/// A fitted source-supported corner at an existing interior contour sample.
/// Both children use the parent cubic's forward orientation.
pub(super) struct SourceSplit {
    pub slot: usize,
    pub node: usize,
    pub curves: [[f64; 8]; 2],
}

fn interval_offset(size: usize, first: usize, sample: usize) -> usize {
    if sample >= first { sample - first } else { size - first + sample }
}

pub(super) fn interior_sample(contour: &[usize], edge: &FittedEdge, node: usize) -> Option<usize> {
    let len = contour.len();
    let first = edge[5] as usize;
    let last = edge[6] as usize;
    let length = interval_offset(len, first, last);
    (1..length).map(|offset| (first + offset) % len).find(|&sample| contour[sample] == node)
}

/// Publish every side of each split together. The original slot stays with
/// the first child, so unrelated curve IDs, contour samples and regions stay stable.
pub(super) fn publish_splits(g: &mut FittedGeometry, splits: &[SourceSplit]) -> Option<()> {
    if splits.is_empty() { return Some(()); }
    let old_slots = g.cubic_storage_slots;
    let mut by_slot = vec![None; old_slots];
    for (i, split) in splits.iter().enumerate() {
        let node = g.nodes.get(split.node)?;
        if node.kind != 2 || node.cubic != split.slot as i32 || by_slot.get_mut(split.slot)?.replace(i).is_some() {
            return None;
        }
        if split.curves[0][6..8] != split.curves[1][0..2] {
            return None;
        }
    }

    // Validate ownership and orientation against the same graph snapshot
    // before editing any node or curve. A region can refer to a reversed span.
    let mut occurrences = vec![[0usize; 2]; splits.len()];
    let mut slots = vec![None; old_slots];
    for (index, cubic) in g.cubics.iter().enumerate() {
        slots[cubic.index] = Some(index);
    }
    for region in &g.regions {
        for edge in &region.edges {
            if edge[1] == 0 { continue; }
            let Some(i) = by_slot[edge[0] as usize] else { continue; };
            let split = &splits[i];
            interior_sample(&region.contour, edge, split.node)?;
            let side = usize::from(edge[1] == 2);
            let start = if side == 0 { edge[3] } else { edge[4] } as usize;
            let end = if side == 0 { edge[4] } else { edge[3] } as usize;
            let a = &g.nodes[start];
            let b = &g.nodes[end];
            if [a.x, a.y] != split.curves[0][0..2] || [b.x, b.y] != split.curves[1][6..8] {
                return None;
            }
            occurrences[i][side] += 1;
        }
    }
    for (i, split) in splits.iter().enumerate() {
        slots[split.slot]?;
        // The face around an island holds no edge of its outline.
        if !matches!(occurrences[i], [1, 0 | 1]) {
            return None;
        }
    }

    let (regions, nodes) = (&mut g.regions, &mut g.nodes);
    for region in regions {
        let split_count = region.edges.iter()
            .filter(|edge| edge[1] != 0 && by_slot[edge[0] as usize].is_some())
            .count();
        if split_count == 0 { continue; }
        let mut edges = Vec::with_capacity(region.edges.len() + split_count);
        for edge in std::mem::take(&mut region.edges) {
            let Some(i) = (edge[1] != 0).then(|| by_slot[edge[0] as usize]).flatten() else {
                edges.push(edge);
                continue;
            };
            let split = &splits[i];
            let sample = interior_sample(&region.contour, &edge, split.node).expect("validated split sample");
            let second_slot = old_slots + i;
            let mut first = edge;
            let mut second = edge;
            first[4] = split.node as i64;
            first[6] = sample as i64;
            second[3] = split.node as i64;
            second[5] = sample as i64;
            if edge[1] == 2 { first[0] = second_slot as i64; }
            else { second[0] = second_slot as i64; }
            for child in [first, second] {
                let start = child[5] as usize;
                let len = region.contour.len();
                let distance = interval_offset(len, start, child[6] as usize);
                for k in 1..distance {
                    let node = region.contour[(start + k) % len];
                    nodes[node].cubic = child[0] as i32;
                }
                edges.push(child);
            }
        }
        region.edges = edges;
    }
    for (i, split) in splits.iter().enumerate() {
        let node = &mut nodes[split.node];
        [node.x, node.y] = [split.curves[0][6], split.curves[0][7]];
        node.kind = 4;
        node.cubic = -1;
        g.cubics[slots[split.slot].unwrap()].points = split.curves[0];
        g.cubics.push(Cubic { index: old_slots + i, points: split.curves[1] });
    }
    g.cubic_storage_slots = old_slots + splits.len();
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{contour_fitting::FitRegion, fitting::FitNode};

    #[test]
    fn both_incident_regions_reference_the_same_new_corner_in_opposite_order() {
        let nodes = [(1., 0.), (1., 1.), (1., 2.)].into_iter().enumerate().map(|(i, (x, y))| {
            FitNode { x, y, kind: if i == 1 { 2 } else { 4 }, cubic: if i == 1 { 0 } else { -1 } }
        }).collect();
        let region = |contour: Vec<usize>, edge: FittedEdge| FitRegion {
            bgra: [0; 4], color_index: 0, parent: -1, pixel_count: 1,
            contour, boundary: Vec::new(), edges: vec![edge],
        };
        let mut g = FittedGeometry {
            layers: None, cubic_storage_slots: 1, nodes,
            cubics: vec![Cubic { index: 0, points: [1.,0.,1.,0.5,1.,1.5,1.,2.] }],
            regions: vec![region(vec![0,1,2], [0,1,1,0,2,0,2]), region(vec![2,1,0], [0,2,0,2,0,0,2])],
        };
        let change = SourceSplit {
            slot: 0, node: 1,
            curves: [[1.,0.,1.125,0.3,1.25,0.7,1.25,1.], [1.25,1.,1.25,1.3,1.125,1.7,1.,2.]],
        };
        publish_splits(&mut g, &[change]).unwrap();
        assert_eq!(g.cubic_storage_slots, 2);
        assert_eq!(g.regions[0].edges, [[0,1,1,0,1,0,1], [1,1,1,1,2,1,2]]);
        assert_eq!(g.regions[1].edges, [[1,2,0,2,1,0,1], [0,2,0,1,0,1,2]]);
        assert_eq!((g.nodes[1].x, g.nodes[1].y, g.nodes[1].kind), (1.25, 1., 4));
    }

    #[test]
    fn an_island_is_split_on_its_only_side() {
        let nodes = [(1., 0.), (1., 1.), (1., 2.)].into_iter().enumerate().map(|(i, (x, y))| {
            FitNode { x, y, kind: if i == 1 { 2 } else { 4 }, cubic: if i == 1 { 0 } else { -1 } }
        }).collect();
        let mut g = FittedGeometry {
            layers: None, cubic_storage_slots: 1, nodes,
            cubics: vec![Cubic { index: 0, points: [1.,0.,1.,0.5,1.,1.5,1.,2.] }],
            regions: vec![FitRegion {
                bgra: [0; 4], color_index: 0, parent: 1, pixel_count: 1,
                contour: vec![0, 1, 2], boundary: Vec::new(), edges: vec![[0, 1, 1, 0, 2, 0, 2]],
            }],
        };
        let change = SourceSplit { slot: 0, node: 1, curves: [[1.,0.,1.,0.3,1.,0.7,1.,1.], [1.,1.,1.,1.3,1.,1.7,1.,2.]] };
        publish_splits(&mut g, &[change]).unwrap();
        assert_eq!(g.regions[0].edges, [[0, 1, 1, 0, 1, 0, 1], [1, 1, 1, 1, 2, 1, 2]]);
    }
}
