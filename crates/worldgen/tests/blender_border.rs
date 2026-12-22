//! `Blender.generateBorderTicks` (Blender) and the carving filter of `Blender.of`
//! (Blender), checked against the rules as the Java reads them: the marks a chunk gets
//! at the old area's bottom and top, along faces of the other generation, and the carving footprint.

use mc_data::block::BlockState;
use mc_worldgen::blender::{generate_border_ticks, BorderChunk, Blender};
use mc_worldgen::blending::BlendingData;
use std::collections::BTreeSet;

/// Area sections -4..20: blocks -64..320 (the overworld range).
fn old_area() -> BlendingData {
    BlendingData::from_packed(-4, 20, None)
}

#[derive(Default)]
struct FakeChunk {
    leaves: BTreeSet<(i32, i32, i32)>,
    fluids: BTreeSet<(i32, i32, i32)>,
    motion_height: i32,
    marks: Vec<(i32, i32, i32)>,
}

impl BorderChunk for FakeChunk {
    fn block_state(&self, x: i32, y: i32, z: i32) -> BlockState {
        let leaf = self.leaves.contains(&(x, y, z));
        // A leaf is any state of `minecraft:oak_leaves`; everything else is air.
        let name = if leaf { "minecraft:oak_leaves" } else { "minecraft:air" };
        mc_data::block::Block::from_name(name).expect("block").default_state()
    }
    fn fluid_is_empty(&self, x: i32, y: i32, z: i32) -> bool {
        !self.fluids.contains(&(x, y, z))
    }
    fn motion_blocking_height(&self, _x: i32, _z: i32) -> i32 {
        self.motion_height
    }
    fn mark_pos_for_post_processing(&mut self, x: i32, y: i32, z: i32) {
        self.marks.push((x, y, z));
    }
}

#[test]
fn no_blending_data_means_no_border_ticks() {
    let mut chunk = FakeChunk {
        leaves: [(3, -64, 3)].into_iter().collect(),
        ..Default::default()
    };
    generate_border_ticks(&mut chunk, None, |_, _| false);
    assert!(chunk.marks.is_empty());
}

#[test]
fn old_neighbours_mark_only_the_area_bottom_and_top() {
    // A leaf at the area's bottom (y = -64) and one just below it (y = -65): both are ticked, the second
    // one from the `oldMinY - 1` row.
    let mut chunk = FakeChunk {
        leaves: [(3, -64, 3), (4, -65, 4)].into_iter().collect(),
        motion_height: 0,
        ..Default::default()
    };
    generate_border_ticks(&mut chunk, Some(&old_area()), |_, _| true);
    // Vanilla walks x, then z, then the four rows (Blender): x = 3 comes first.
    assert_eq!(chunk.marks, vec![(3, -64, 3), (4, -65, 4)]);
}

#[test]
fn a_neighbour_of_the_other_generation_marks_its_face() {
    // The east neighbour is new (not old): the x = 15 column is ticked from the area bottom up to the
    // motion-blocking height (capped at the area top), +1 exclusive.
    let mut chunk = FakeChunk {
        leaves: [(15, -60, 7)].into_iter().collect(),
        motion_height: -58,
        ..Default::default()
    };
    generate_border_ticks(&mut chunk, Some(&old_area()), |dx, dz| !(dx == 1 && dz == 0));
    assert_eq!(chunk.marks, vec![(15, -60, 7)], "the leaf sits in the east face's range");
}

#[test]
fn carving_filter_keeps_the_old_footprint() {
    // Only the centre chunk has old data: the footprint is x and z in 0..16, y within the old area.
    let centre = Blender::of(0, 0, true, |x, z| (x == 0 && z == 0).then(old_area));
    let filter = centre.carving_filter().expect("a centre with old data has a carving filter");
    assert!(filter.test(8, 64, 8), "inside the old footprint");
    assert!(!filter.test(8, -200, 8), "far below the old area");
    assert!(!filter.test(8, 64, 40), "far outside in z");

    // No old data anywhere: no filter.
    let none = Blender::of(0, 0, true, |_, _| None);
    assert!(none.carving_filter().is_none());
    assert!(none.is_empty());
}
