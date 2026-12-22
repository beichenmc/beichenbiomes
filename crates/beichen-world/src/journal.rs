//! Arena block journal — first-write originals for a bounded world region,
//! so a mode that reuses cells can undo what a round left behind.
//!
//! Why: the meetups pregenerated arena bank (`arena_bank.json`, see
//! `plugins/lib/meetups/src/grid.rs`) cycles the OVERWORLD grid over a fixed set
//! of cells, while the Java plugin never revisits an OVERWORLD cell in a
//! session (its `VenueGrid` rows grow without bound). Everything a Java round
//! leaves in the world — death pedestals (`DeathHandler.buildPedestal`),
//! scenario death chests, player-placed blocks, fluid spills — is therefore
//! harmless there but would leak into the next round that lands on the same
//! Rust cell. The journal records the original state of every position the
//! round changes (first write wins) and restores them when the cell is
//! consumed.
//!
//! Bounded by its region: one `HashMap<BlockPos, JournalEntry>` for the active
//! region, with no fixed cap (a restore must cover every first write), cleared
//! on restore. Recording is O(1)
//! per write behind an active-region test; nothing is done per tick.

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_nbt::Compound;
use rustc_hash::FxHashMap;

/// World-space box a journal is scoped to (inclusive bounds). The mode uses
/// the arena-cell square for recording and the fill band for restore
/// exclusion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JournalRegion {
    pub min_x: i32,
    pub max_x: i32,
    pub min_z: i32,
    pub max_z: i32,
    pub min_y: i32,
    pub max_y: i32,
}

impl JournalRegion {
    /// Build from two corners (order-insensitive).
    pub fn from_corners(a: BlockPos, b: BlockPos) -> Self {
        Self {
            min_x: a.x.min(b.x),
            max_x: a.x.max(b.x),
            min_z: a.z.min(b.z),
            max_z: a.z.max(b.z),
            min_y: a.y.min(b.y),
            max_y: a.y.max(b.y),
        }
    }

    pub fn contains(&self, pos: BlockPos) -> bool {
        pos.x >= self.min_x
            && pos.x <= self.max_x
            && pos.z >= self.min_z
            && pos.z <= self.max_z
            && pos.y >= self.min_y
            && pos.y <= self.max_y
    }
}

/// The original state of one journaled position.
#[derive(Clone, Debug)]
pub struct JournalEntry {
    /// Block state before the round's first write to this position.
    pub state: BlockState,
    /// Block-entity compound before that write (`None` = the position had
    /// no block entity).
    pub be: Option<Compound>,
}

/// One bounded journal for the currently active region.
#[derive(Default)]
pub struct BlockJournal {
    region: Option<JournalRegion>,
    entries: FxHashMap<BlockPos, JournalEntry>,
}

impl BlockJournal {
    /// Arm the journal for `region` (clears any previous entries — a round's
    /// journal is always restored before the next round arms).
    pub fn begin(&mut self, region: JournalRegion) {
        self.region = Some(region);
        self.entries.clear();
    }

    pub fn active(&self) -> bool {
        self.region.is_some()
    }

    /// Whether a write to `pos` should be recorded (active + in region).
    pub fn wants(&self, pos: BlockPos) -> bool {
        self.region.is_some_and(|r| r.contains(pos))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Record the first write to `pos` (`or_insert` — later writes keep the
    /// original). There is no cap: a round's restore must cover every position
    /// it changed. Memory is bounded by the journal region, which is one arena
    /// cell. A 65,536 cap dropped the leftovers past it, and the reset then left
    /// them in the reused cell (staging soak, 2026-11-05).
    pub fn record(&mut self, pos: BlockPos, state: BlockState, be: Option<Compound>) {
        self.entries.entry(pos).or_insert(JournalEntry { state, be });
    }

    /// Disarm and take every entry whose position is NOT inside `exclude`,
    /// or whose recorded original was a fluid/air (the `exclude` region is
    /// the arena's water-fill band: positions that were water/air there
    /// belong to the fill job, while a replaced *solid* — a pedestal's
    /// valuable block, a player-built block — must still be restored).
    /// Returns `(pos, entry)` in deterministic order.
    pub fn take_excluding(&mut self, exclude: JournalRegion) -> Vec<(BlockPos, JournalEntry)> {
        self.region = None;
        let mut out: Vec<(BlockPos, JournalEntry)> = Vec::with_capacity(self.entries.len());
        for (pos, entry) in self.entries.drain() {
            if exclude.contains(pos) && !entry.state.physics().solid {
                continue;
            }
            out.push((pos, entry));
        }
        out.sort_by_key(|(p, _)| (p.y, p.x, p.z));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::block::Block;

    fn state(name: &str) -> BlockState {
        Block::from_name(name).map(|b| b.default_state()).expect("block")
    }

    #[test]
    fn first_write_wins_and_restore_clears() {
        let mut j = BlockJournal::default();
        let region = JournalRegion::from_corners(
            BlockPos::new(-2, 0, -2),
            BlockPos::new(2, 8, 2),
        );
        j.begin(region);
        let p = BlockPos::new(1, 3, 1);
        j.record(p, state("minecraft:stone"), None);
        j.record(p, state("minecraft:diamond_block"), None);
        assert_eq!(j.len(), 1, "first write wins");
        let taken = j.take_excluding(JournalRegion::default());
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].1.state.block().name(), "minecraft:stone");
        assert!(j.is_empty() && !j.active(), "cleared + disarmed");
    }

    #[test]
    fn out_of_region_writes_are_not_recorded() {
        let mut j = BlockJournal::default();
        j.begin(JournalRegion::from_corners(
            BlockPos::new(0, 0, 0),
            BlockPos::new(10, 10, 10),
        ));
        assert!(j.wants(BlockPos::new(5, 5, 5)));
        assert!(!j.wants(BlockPos::new(11, 5, 5)));
        assert!(!j.wants(BlockPos::new(5, 11, 5)));
        // Disarmed → nothing wanted.
        let off = BlockJournal::default();
        assert!(!off.wants(BlockPos::new(0, 0, 0)));
    }

    #[test]
    fn exclude_skips_fluid_originals_but_keeps_replaced_solids() {
        let mut j = BlockJournal::default();
        j.begin(JournalRegion::from_corners(
            BlockPos::new(0, 0, 0),
            BlockPos::new(20, 20, 20),
        ));
        let band = JournalRegion::from_corners(
            BlockPos::new(0, 0, 0),
            BlockPos::new(20, 6, 20),
        );
        let water_pos = BlockPos::new(3, 4, 3);
        let solid_pos = BlockPos::new(4, 6, 4);
        let above_pos = BlockPos::new(5, 9, 5);
        j.record(water_pos, state("minecraft:water"), None);
        j.record(solid_pos, state("minecraft:grass_block"), None);
        j.record(above_pos, state("minecraft:cobblestone"), None);
        let taken = j.take_excluding(band);
        let positions: Vec<_> = taken.iter().map(|(p, _)| *p).collect();
        assert!(
            !positions.contains(&water_pos),
            "fluid originals inside the fill band stay with the fill job"
        );
        assert!(positions.contains(&solid_pos), "replaced solid restored");
        assert!(positions.contains(&above_pos), "above the band restored");
    }

    /// A restore must cover every first write, however many: a round that
    /// writes more than 65,536 distinct positions (the old cap) gets all of
    /// them back. The positions are solid originals outside the fill band, so
    /// `take_excluding` keeps each one.
    #[test]
    fn a_restore_covers_more_than_65536_distinct_positions() {
        let mut j = BlockJournal::default();
        j.begin(JournalRegion::from_corners(BlockPos::new(0, 0, 0), BlockPos::new(299, 100, 299)));
        let n = 70_000usize;
        for i in 0..n {
            let pos = BlockPos::new((i % 300) as i32, 70, (i / 300) as i32);
            j.record(pos, state("minecraft:stone"), None);
        }
        assert_eq!(j.len(), n, "every distinct first write is recorded");
        let taken = j.take_excluding(JournalRegion::default());
        assert_eq!(taken.len(), n, "the restore hands back every original");
    }

    /// The arena fill is unjournaled on the state path (`set_blocks_unjournaled`), but the journal itself must still cope with a
    /// fill-sized burst: a round's real leftover after ~240k recorded writes is still recorded and restored.
    #[test]
    fn a_round_leftover_after_a_large_burst_is_still_restored() {
        let mut j = BlockJournal::default();
        let region = JournalRegion::from_corners(BlockPos::new(0, 0, 0), BlockPos::new(199, 100, 199));
        j.begin(region);
        for x in 0..200 {
            for z in 0..200 {
                for y in 57..=62 {
                    j.record(BlockPos::new(x, y, z), state("minecraft:water"), None);
                }
            }
        }
        j.record(BlockPos::new(7, 70, 7), state("minecraft:air"), None);
        assert_eq!(j.len(), 200 * 200 * 6 + 1, "the leftover is recorded after the burst");
        let taken = j.take_excluding(JournalRegion::from_corners(BlockPos::new(0, 57, 0), BlockPos::new(199, 62, 199)));
        assert!(
            taken.iter().any(|(p, _)| *p == BlockPos::new(7, 70, 7)),
            "the round's leftover is handed back"
        );
    }

    #[test]
    fn be_snapshot_is_kept() {
        let mut j = BlockJournal::default();
        j.begin(JournalRegion::from_corners(
            BlockPos::new(0, 0, 0),
            BlockPos::new(4, 4, 4),
        ));
        let mut tag = Compound::new();
        tag.put_str("id", "minecraft:chest");
        j.record(BlockPos::new(1, 1, 1), state("minecraft:chest"), Some(tag));
        let taken = j.take_excluding(JournalRegion::default());
        assert!(taken[0].1.be.is_some(), "block-entity NBT snapshotted");
    }
}
