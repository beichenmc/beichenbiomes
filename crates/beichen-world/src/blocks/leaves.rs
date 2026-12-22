//! Leaves (`LeavesBlock`): distance, decay, scheduled retick.

use std::sync::LazyLock;

use super::dir;
use super::connect::offset;
use super::{at, prop, schedule_tick, set};
use crate::access::LevelAccess;
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};

/// Digit names for `set(state, "distance", …)`, so a distance write allocates nothing.
const DISTANCE_NAMES: [&str; 8] = ["0", "1", "2", "3", "4", "5", "6", "7"];

/// The leaf facts read per neighbour and per shape update, one entry per global state id (`LEAF_FACTS`). Vanilla reads
/// `hasProperty`/`getValue` and `is(BlockTags...)` on every call; the table answers the same questions by index.
#[derive(Clone, Copy)]
struct LeafFacts {
    /// `LeavesBlock.getOptionalDistanceAt` (see [`distance_at`]).
    distance_at: u8,
    /// The state's own `distance` property, or 7 when it has none (the stored distance `updateShape` compares).
    distance: u8,
    /// `persistent == "true"`.
    persistent: bool,
}

static LEAF_FACTS: LazyLock<Box<[LeafFacts]>> =
    LazyLock::new(|| (0..BlockState::count()).map(|id| leaf_facts(BlockState(id as u16))).collect());

/// The string/tag form of [`LeafFacts`], evaluated once per state to build `LEAF_FACTS`. The unit test compares the
/// table against it for every state.
fn leaf_facts(state: BlockState) -> LeafFacts {
    let own = prop(state, "distance").and_then(|v| v.parse::<u32>().ok());
    let distance_at = if state.is_in_tag("minecraft:prevents_nearby_leaf_decay") {
        0
    } else if !state.is_in_tag("minecraft:leaves") {
        7
    } else {
        own.map_or(7, |d| d.min(7))
    };
    LeafFacts {
        distance_at: u8::try_from(distance_at).expect("leaf distance is 0..=7"),
        distance: u8::try_from(own.unwrap_or(7)).expect("distance property is 0..=7"),
        persistent: prop(state, "persistent") == Some("true"),
    }
}

#[inline]
fn facts(state: BlockState) -> LeafFacts {
    LEAF_FACTS[state.0 as usize]
}

/// `LeavesBlock.getOptionalDistanceAt`: `#prevents_nearby_leaf_decay` (which holds `#logs`)
/// 0; `state.hasProperty(DISTANCE)` → its value; else 7. `hasProperty` compares Property references
/// (`StateHolder.valueIndex`), and only leaves declare `BlockStateProperties.DISTANCE`: a scaffold's `distance`
/// (`STABILITY_DISTANCE`, same name, another object) does not count, so it reads 7.
#[inline]
fn distance_at(state: BlockState) -> u32 {
    u32::from(facts(state).distance_at)
}

#[inline(always)]
pub(crate) fn leaf_own_distance(state: BlockState) -> u32 {
    u32::from(facts(state).distance)
}

#[inline(always)]
pub(crate) fn leaf_neighbor_distance(state: BlockState) -> u32 {
    u32::from(facts(state).distance_at)
}

/// `LeavesBlock.updateDistance`: min over 6 neighbors + 1, cap 7.
pub fn leaf_distance(server: &impl LevelAccess, state: BlockState, pos: BlockPos) -> BlockState {
    let mut d = 7u32;
    // Keep the borrow inside this read-only pass. Cross-border neighbours,
    // cold chunks and custom level views still use the host's block lookup.
    let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
    let chunk = server.hot_chunk(cp);
    for dirn in dir::ALL {
        let p = offset(pos, dirn);
        let n = match chunk {
            Some(c) if p.x >> 4 == cp.x && p.z >> 4 == cp.z => c.get_block(p),
            _ => at(server, p),
        };
        d = d.min(distance_at(n).saturating_add(1).min(7));
        if d == 1 {
            break;
        }
    }
    set(state, "distance", DISTANCE_NAMES[d as usize])
}

/// Read-only `CachedWorld4x4` variant of [`leaf_distance`] for parallel offline verification.
#[inline]
pub(crate) fn leaf_distance_cached(
    cached: &crate::state::CachedWorld4x4<'_>,
    state: BlockState,
    pos: BlockPos,
) -> BlockState {
    let mut d = 7u32;
    for dirn in dir::ALL {
        let p = offset(pos, dirn);
        let n = cached.block_state(p);
        d = d.min(distance_at(n).saturating_add(1).min(7));
        if d == 1 {
            break;
        }
    }
    set(state, "distance", DISTANCE_NAMES[d as usize])
}

/// Whether a shape update must schedule the delay-1 distance retick: only
/// when the stored distance disagrees with the neighbour-implied one
/// (`distance_at(neighbor) + 1`, uncapped). A neighbour-implied 8 (air,
/// stone) disagrees with every stored distance, so it schedules; an exactly
/// matching distance (including 7 against a distance-7 neighbour) does not —
/// scheduling there anyway consumed a sub-tick number per shape update.
fn leaf_needs_retick(cur: u32, neighbor_distance: u32) -> bool {
    cur != neighbor_distance
}

/// `LeavesBlock.updateShape`: a delay-1 retick when the neighbour's distance disagrees with
/// the stored one (see [`leaf_needs_retick`]). The waterlogged water reschedule is the generic pass in `blocks::update_shape`
/// (`LeavesBlock` is in `WATER_RESCHEDULE_CLASSES`); doing it here as well scheduled a second, deduplicated tick and
/// consumed an extra sub-tick number per shape update. `distanceFromNeighbor` is NOT capped at 7:
/// a neighbour at distance 7 (air, stone) gives 8, which differs from every stored distance, so the tick is scheduled.
/// Capping it at 7 compared 7 against the stored 7 and skipped the tick, which changed sub-tick order.
pub fn leaf_shape(server: &mut impl crate::access::ShapeContext, state: BlockState, pos: BlockPos, neighbor_state: BlockState) -> BlockState {
    let cur: u32 = u32::from(facts(state).distance);
    let neighbor_distance = distance_at(neighbor_state) + 1;
    if leaf_needs_retick(cur, neighbor_distance) {
        schedule_tick(server, pos, state.block(), 1);
    }
    state
}

/// `LeavesBlock.tick`: recompute distance (`setBlock ... 3`).
pub fn leaf_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let next = leaf_distance(server, state, pos);
    if next != state {
        server.set_block(pos, next, 3);
    }
}

/// `LeavesBlock.decaying` = !persistent && distance == 7.
pub fn leaf_decaying(state: BlockState) -> bool {
    let f = facts(state);
    !f.persistent && f.distance == 7
}

/// `LeavesBlock.randomTick`: decay → drop + remove
/// (drops via mc-loot).
///
/// Paper wraps the two vanilla lines in a `LeavesDecayEvent`
/// ( #0): the event fires
/// before `dropResources`, and the block is re-read afterwards (a listener
/// may have replaced it). No Java listener cancels the event
/// `AppleRateListener` only adds an apple — so the port keeps the removal
/// unconditional and treats the hook as observe-only: the stacks it returns
/// are spawned at the block centre after the vanilla drops, matching Java's
/// next-tick `runTask(...dropItemNaturally)`.
pub fn leaf_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if !leaf_decaying(state) {
        return;
    }
    // Empty `Vec` costs nothing until a hook pushes (the hot leaf path is
    // allocation-free when no decay listener is installed).
    let mut extra_drops = Vec::new();
    server.leaves_decay_hook(pos, state, &mut extra_drops);
    // `if (event.isCancelled() || !level.getBlockState(pos).is(this)) return;`
    // — the re-read is `state.is(this)` against the same block.
    if server.get_block(pos).block() != state.block() {
        return;
    }
    // `LeavesBlock.randomTick`: `dropResources(state, level, pos)`, then
    // `level.removeBlock(pos, false)`. Not `destroyBlock`: a decay plays no break effect and posts no `BLOCK_DESTROY`.
    crate::update::drop_block_resources(server, pos, state, None);
    server.set_block(pos, crate::update::legacy_block_for(state), crate::update::flags::UPDATE_ALL);
    for stack in extra_drops {
        server.spawn_item_entity_at(pos, stack);
    }
}

/// Placement: player-placed leaves are persistent.
pub fn leaf_place(server: &impl LevelAccess, me: BlockState, pos: BlockPos) -> BlockState {
    let s = set(me, "persistent", "true");
    leaf_distance(server, s, pos)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::block::Block;

    /// The pre-table `distance_at`: tag lookups and a property scan per call. The oracle for `LEAF_FACTS`.
    fn distance_at_by_lookup(state: BlockState) -> u32 {
        if state.block().is_in_tag("minecraft:prevents_nearby_leaf_decay") {
            return 0;
        }
        if !state.block().is_in_tag("minecraft:leaves") {
            return 7;
        }
        match prop(state, "distance").and_then(|v| v.parse::<u32>().ok()) {
            Some(d) => d.min(7),
            None => 7,
        }
    }

    fn own_distance_by_lookup(state: BlockState) -> u32 {
        prop(state, "distance").and_then(|v| v.parse::<u32>().ok()).unwrap_or(7)
    }

    #[test]
    fn leaf_table_equals_string_lookups_for_every_state() {
        for id in 0..BlockState::count() {
            let state = BlockState(id as u16);
            let name = state.block().name();
            assert_eq!(distance_at(state), distance_at_by_lookup(state), "distance_at {name} state {id}");
            assert_eq!(u32::from(facts(state).distance), own_distance_by_lookup(state), "distance {name} state {id}");
            let persistent = prop(state, "persistent") == Some("true");
            assert_eq!(facts(state).persistent, persistent, "persistent {name} state {id}");
            let decaying = !persistent && own_distance_by_lookup(state) == 7;
            assert_eq!(leaf_decaying(state), decaying, "decaying {name} state {id}");
        }
    }

    /// Every leaf kind (oak, mangrove, azalea, cherry, pale oak, ...) reads its own distance; every log is a
    /// distance-0 source (`#prevents_nearby_leaf_decay`).
    #[test]
    fn every_leaf_and_log_block_is_covered() {
        let mut leaves = 0;
        for &id in mc_data::tags::sorted("minecraft:block", "minecraft:leaves").expect("leaves tag") {
            for state in Block(id).states().map(BlockState) {
                assert_eq!(distance_at(state), own_distance_by_lookup(state).min(7), "{}", state.block().name());
                leaves += 1;
            }
        }
        assert!(leaves > 0);
        let mut logs = 0;
        for &id in mc_data::tags::sorted("minecraft:block", "minecraft:logs").expect("logs tag") {
            for state in Block(id).states().map(BlockState) {
                assert_eq!(distance_at(state), 0, "{}", state.block().name());
                logs += 1;
            }
        }
        assert!(logs > 0);
    }

    /// The retick predicate over the full (stored, neighbour-implied) grid:
    /// schedules exactly on disagreement, including the uncapped neighbour
    /// distance 8 against a stored 7; exact matches (7 against 7, 4 against 4)
    /// never schedule.
    #[test]
    fn retick_only_on_distance_disagreement() {
        for cur in 0..=7u32 {
            for nd in 1..=8u32 {
                assert_eq!(leaf_needs_retick(cur, nd), cur != nd, "cur={cur} nd={nd}");
            }
        }
        assert!(leaf_needs_retick(7, 8), "air/stone neighbour (nd=8) against stored 7 still schedules");
        assert!(!leaf_needs_retick(7, 7), "distance-7 neighbour against stored 7 does not schedule");
        assert!(!leaf_needs_retick(4, 4), "matching distance does not schedule");
    }

    #[test]
    fn distance_write_matches_formatted_digit() {
        let leaves = Block::from_name("minecraft:oak_leaves").expect("oak_leaves").default_state();
        for d in 0..=7u32 {
            let written = set(leaves, "distance", DISTANCE_NAMES[d as usize]);
            assert_eq!(written, set(leaves, "distance", &d.to_string()), "distance {d}");
        }
    }
}
