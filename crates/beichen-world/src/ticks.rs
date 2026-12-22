//! Scheduled ticks (`LevelTicks`), random ticks (`ServerLevel.tickChunk`),
//! and the world RNG (`Level.random` / `Level.randValue`).
//!
//! Vanilla anchors:
//! - `LevelTicks` — per-chunk
//!   `LevelChunkTicks` priority queues merged through
//!   `containersToTick` (`INTRA_TICK_DRAIN_ORDER` = priority, then
//!   `subTickOrder`), collected up to 65536 per tick then run in order.
//! - `ScheduledTick` — `DRAIN_ORDER` =
//!   (triggerTick, priority, subTickOrder); dedup key = (pos, type).
//! - `TickPriority` — EXTREMELY_HIGH(-3) ..
//!   EXTREMELY_LOW(3).
//! - `ServerLevel` —
//!   `blockTicks.tick(65536) → fluidTicks.tick(65536)` each game tick.
//! - `ServerLevel` — `tickChunk`:
//!   `randValue` LCG `randValue*3 + 1013904223`, `randomTickSpeed`
//!   iterations over every `isRandomlyTicking` section.
//! - `Level` —
//!   `getBlockRandomPos` bit layout `val&15`, `(val>>8)&15`,
use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;
use std::sync::OnceLock;

use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos};
use mc_random::LegacyRandomSource;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::access::LevelAccess;
use mc_world::chunk::SavedTick;

/// Compact L1-cache-resident bitset (~3.5 KiB) indexing `BlockState.0` for
/// `phys.randomly_ticking || phys.fluid_randomly_ticking`. Avoids random lookups
/// into the >1 MiB global `PHYSICS` table on the 95%+ inert picks inside
/// `tick_chunk`'s innermost random-tick loop.
fn random_ticking_bits() -> &'static [u64] {
    static BITS: OnceLock<Box<[u64]>> = OnceLock::new();
    BITS.get_or_init(|| {
        let state_count = mc_data::block::state_count();
        let words = (state_count + 63) / 64;
        let mut bits = vec![0u64; words];
        for id in 0..state_count {
            let phys = BlockState(id as u16).physics();
            if phys.randomly_ticking || phys.fluid_randomly_ticking {
                bits[id >> 6] |= 1u64 << (id & 63);
            }
        }
        bits.into_boxed_slice()
    })
}

/// Compact bitset (~3.5 KiB) of `BlockState.0` values with `physics().ignited_by_lava`.
/// Used on parallel worker threads to reject underground lava random ticks in O(palette)
/// when no flammable block exists in the reachable sections.
fn ignited_by_lava_bits() -> &'static [u64] {
    static BITS: OnceLock<Box<[u64]>> = OnceLock::new();
    BITS.get_or_init(|| {
        let state_count = mc_data::block::state_count();
        let words = (state_count + 63) / 64;
        let mut bits = vec![0u64; words];
        for id in 0..state_count {
            if BlockState(id as u16).physics().ignited_by_lava {
                bits[id >> 6] |= 1u64 << (id & 63);
            }
        }
        bits.into_boxed_slice()
    })
}

const RTF_NORMAL: u8 = 0;
const RTF_ALWAYS_NOOP: u8 = 1;
const RTF_SPREADING_SOIL: u8 = 2;
const RTF_DRIPSTONE_STALACTITE: u8 = 3;
const RTF_SULFUR_STALACTITE: u8 = 4;
const RTF_LAVA: u8 = 5;

struct RtFilterTables {
    kind: Box<[u8]>,
    dirt_state_id: u16,
    snow_layer1_state: Option<BlockState>,
    mud_block: Option<Block>,
    dripstone_block: Option<Block>,
    sulfur_block: Option<Block>,
    water_id: u16,
    lava_id: u16,
    cauldron_blocks: [Option<Block>; 3],
    cauldron_bits: Box<[u64]>,
}

fn rt_filter_tables() -> &'static RtFilterTables {
    static TABLES: OnceLock<RtFilterTables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let state_count = mc_data::block::state_count();
        let mut kind = vec![RTF_NORMAL; state_count];
        let lava_id = crate::fluid::FluidKind::LAVA.id();
        let flowing_lava_id = crate::fluid::FluidKind::FLOWING_LAVA.id();
        for id in 0..state_count {
            let st = BlockState(id as u16);
            let phys = st.physics();
            if !(phys.randomly_ticking || phys.fluid_randomly_ticking) {
                continue;
            }
            let b = st.block();
            let name = b.name();
            if matches!(name, "minecraft:grass_block" | "minecraft:mycelium" | "minecraft:podzol") {
                kind[id] = RTF_SPREADING_SOIL;
            } else if name == "minecraft:pointed_dripstone" {
                if crate::blocks::dripstone::is_stalactite(st) {
                    kind[id] = RTF_DRIPSTONE_STALACTITE;
                } else {
                    kind[id] = RTF_ALWAYS_NOOP;
                }
            } else if name == "minecraft:sulfur_spike" {
                if crate::blocks::dripstone::is_stalactite(st) {
                    kind[id] = RTF_SULFUR_STALACTITE;
                } else {
                    kind[id] = RTF_ALWAYS_NOOP;
                }
            } else if b.is_in_tag("minecraft:leaves") {
                if !crate::blocks::leaves::leaf_decaying(st) {
                    kind[id] = RTF_ALWAYS_NOOP;
                }
            } else if phys.has_fluid
                && (phys.fluid_type == lava_id || phys.fluid_type == flowing_lava_id)
                && !phys.randomly_ticking
                || matches!(name, "minecraft:lava")
            {
                kind[id] = RTF_LAVA;
            }
        }
        let dirt_state_id = Block::from_name("minecraft:dirt")
            .map(|b| b.default_state().0)
            .unwrap_or(u16::MAX);
        let snow_layer1_state = Block::from_name("minecraft:snow")
            .and_then(|b| b.default_state().with_property("layers", "1"));
        let cauldron_blocks = [
            Block::from_name("minecraft:cauldron"),
            Block::from_name("minecraft:water_cauldron"),
            Block::from_name("minecraft:powder_snow_cauldron"),
        ];
        let mut cauldron_bits = vec![0u64; (state_count + 63) / 64];
        for id in 0..state_count {
            let b = BlockState(id as u16).block();
            if b == cauldron_blocks[0].unwrap_or(Block(u16::MAX))
                || b == cauldron_blocks[1].unwrap_or(Block(u16::MAX))
            {
                cauldron_bits[id >> 6] |= 1u64 << (id & 63);
            }
        }
        RtFilterTables {
            kind: kind.into_boxed_slice(),
            dirt_state_id,
            snow_layer1_state,
            mud_block: Block::from_name("minecraft:mud"),
            dripstone_block: Block::from_name("minecraft:dripstone_block"),
            sulfur_block: Block::from_name("minecraft:sulfur"),
            water_id: crate::fluid::FluidKind::WATER.id(),
            lava_id,
            cauldron_blocks,
            cauldron_bits: cauldron_bits.into_boxed_slice(),
        }
    })
}

#[inline(always)]
fn bit_is_set(bits: &[u64], id: u16) -> bool {
    let w = (id as usize) >> 6;
    w < bits.len() && (bits[w] & (1u64 << (id & 63))) != 0
}

/// Read-only parallel eligibility check for `weather::tick_precipitation`.
/// Returns `true` only if `tick_precipitation` can freeze water, accumulate snow,
/// or fill a cauldron at `pos` (eliminating ~99.5% of cold-chunk precipitation probes
/// from the serial tick thread).
#[inline]
fn precip_may_mutate(
    world: &crate::state::World,
    lc: &crate::state::LoadedChunk,
    pos: BlockPos,
    raining: bool,
    max_snow_height: i32,
    sea_level: i32,
    min_y: i32,
    max_y: i32,
    tables: &RtFilterTables,
) -> bool {
    let chunk = &lc.chunk;
    let lx = (pos.x & 15) as usize;
    let lz = (pos.z & 15) as usize;
    let top_y = chunk.heightmaps[mc_world::heightmap::HeightmapKind::MotionBlocking as usize]
        .first_available(lx, lz);
    let below_y = top_y - 1;
    let mut biome_cache: Option<u16> = None;
    let mut get_biome = || -> Option<u16> {
        if let Some(b) = biome_cache {
            return Some(b);
        }
        let idx = chunk.section_index(top_y)?;
        let b = match chunk.sections.get(idx)?.as_ref() {
            Some(sec) => sec.biomes.get(lx, (top_y & 15) as usize, lz),
            None => mc_world::biome_plains(),
        };
        biome_cache = Some(b);
        Some(b)
    };

    // 1) Freeze arm (runs in every weather): check cheap block state BEFORE Perlin noise!
    let below = BlockPos::new(pos.x, below_y, pos.z);
    let below_state = if below_y >= min_y && below_y < max_y {
        chunk.get_block(below)
    } else {
        BlockState::AIR
    };
    if below_y >= min_y && below_y < max_y {
        let phys = below_state.physics();
        if phys.has_fluid
            && phys.fluid_source
            && phys.fluid_type == tables.water_id
            && crate::fluid::is_liquid_block(below_state)
        {
            if let Some(biome) = get_biome() {
                if mc_worldgen::feature::climate::cold_enough_to_snow(
                    biome, below.x, below.y, below.z, sea_level,
                ) && crate::blocks::misc::block_light_of(world, below) < 10
                {
                    let is_water = |p: BlockPos| {
                        let s = if (p.x >> 4) == chunk.pos.x && (p.z >> 4) == chunk.pos.z {
                            chunk.get_block(p)
                        } else {
                            world.block_state(p)
                        };
                        let ph = s.physics();
                        ph.has_fluid && ph.fluid_type == tables.water_id
                    };
                    if !(is_water(BlockPos::new(below.x - 1, below.y, below.z))
                        && is_water(BlockPos::new(below.x + 1, below.y, below.z))
                        && is_water(BlockPos::new(below.x, below.y, below.z - 1))
                        && is_water(BlockPos::new(below.x, below.y, below.z + 1)))
                    {
                        return true;
                    }
                }
            }
        }
    }

    if !raining {
        return false;
    }

    // 2) Snow accumulation arm (only when raining and max_snow_height > 0).
    if max_snow_height > 0 && top_y >= min_y && top_y < max_y {
        let top = BlockPos::new(pos.x, top_y, pos.z);
        let top_state = chunk.get_block(top);
        if top_state.is_air() || top_state.block().name() == "minecraft:snow" {
            if let Some(biome) = get_biome() {
                if crate::weather::biome_precipitation_for(biome, top, sea_level)
                    == crate::weather::Precipitation::Snow
                    && crate::blocks::misc::block_light_of(world, top) < 10
                {
                    return true;
                }
            }
        }
    }

    // 3) Cauldron `handlePrecipitation` arm (only 3 blocks in vanilla).
    let bb = below_state.block();
    if tables.cauldron_blocks.iter().any(|&c| c == Some(bb)) {
        if let Some(biome) = get_biome() {
            if crate::weather::biome_precipitation_for(biome, below, sea_level)
                != crate::weather::Precipitation::None
            {
                return true;
            }
        }
    }

    false
}

/// Out-of-line cold hit filter for `tick_level_random_parallel_with_scratch`.
/// Keeping this out of the hot 3-pick section loop shrinks the inner loop to ~25
/// instructions so the CPU's reorder buffer can overlap DRAM misses across multiple
/// sections simultaneously.
#[inline(never)]
#[cold]
#[allow(clippy::too_many_arguments)]
fn filter_and_push_rt_hit(
    world: &crate::state::World,
    lc: &crate::state::LoadedChunk,
    sec_idx: usize,
    section: &mc_world::section::Section,
    min_x: i32,
    min_y_sec: i32,
    min_z: i32,
    lx: usize,
    ly: usize,
    lz: usize,
    state_hit: BlockState,
    tables: &RtFilterTables,
    ignited_bits: &[u64],
    has_sky_light: bool,
    sky_darken: i32,
    water_evaporates: bool,
    fire_spread_radius: i64,
    player_xyz: &[[f64; 3]],
    min_py: f64,
    max_py: f64,
    hits: &mut Vec<(BlockPos, BlockState)>,
) {
    let fkind = tables.kind.get(state_hit.0 as usize).copied().unwrap_or(RTF_NORMAL);
    if fkind == RTF_ALWAYS_NOOP {
        return;
    }
    let pos = BlockPos::new(
        min_x.wrapping_add(lx as i32),
        min_y_sec.wrapping_add(ly as i32),
        min_z.wrapping_add(lz as i32),
    );
    let is_noop = match fkind {
        RTF_SPREADING_SOIL => {
            let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
            let above_state = if ly < 15 {
                section.get_block(lx, ly + 1, lz)
            } else {
                lc.chunk.get_block(above)
            };
            let stays_alive = if above_state.is_air()
                || tables.snow_layer1_state == Some(above_state)
            {
                true
            } else if above_state.physics().has_fluid {
                false
            } else {
                mc_world::light::shape::light_dampening_into(
                    state_hit,
                    above_state,
                    mc_world::light::shape::Dir::Up,
                    above_state.physics().light_dampening as i32,
                ) < 15
            };
            if !stays_alive {
                false
            } else {
                let sy = above.y >> 4;
                let lidx = sy - lc.chunk.range.min_light_section();
                let lslot = if lidx >= 0 { lc.chunk.light.get(lidx as usize) } else { None };
                let aly = (above.y & 15) as usize;
                let sky_raw = if !has_sky_light {
                    0
                } else if let Some(slot) = lslot
                    && slot.sky.exists()
                {
                    slot.sky.get(lx, aly, lz) as i32
                } else {
                    crate::blocks::misc::sky_light_of(world, above)
                };
                let blk = if let Some(slot) = lslot
                    && slot.block.exists()
                {
                    slot.block.get(lx, aly, lz) as i32
                } else {
                    crate::blocks::misc::block_light_of(world, above)
                };
                if (sky_raw - sky_darken).max(blk) < 9 {
                    true
                } else if lx >= 1 && lx <= 14 && lz >= 1 && lz <= 14 && ly >= 3 && ly <= 14 {
                    !section.maybe_has(|v| v == tables.dirt_state_id)
                } else {
                    false
                }
            }
        }
        RTF_DRIPSTONE_STALACTITE => {
            let above = if ly < 15 {
                section.get_block(lx, ly + 1, lz)
            } else {
                lc.chunk.get_block(BlockPos::new(pos.x, pos.y + 1, pos.z))
            };
            if above.block() == state_hit.block() {
                true
            } else {
                let two_above = if ly < 14 {
                    section.get_block(lx, ly + 2, lz)
                } else {
                    lc.chunk.get_block(BlockPos::new(pos.x, pos.y + 2, pos.z))
                };
                let is_mud = !water_evaporates && tables.mud_block == Some(two_above.block());
                if is_mud {
                    false
                } else {
                    let tp = two_above.physics();
                    let is_water_src =
                        tp.has_fluid && tp.fluid_source && tp.fluid_type == tables.water_id;
                    let is_lava_src =
                        tp.has_fluid && tp.fluid_source && tp.fluid_type == tables.lava_id;
                    if !is_water_src && !is_lava_src {
                        true
                    } else if is_water_src && tables.dripstone_block == Some(above.block()) {
                        // Can grow into stalactite/stalagmite (as well as drip into cauldron).
                        false
                    } else {
                        // Cannot grow (either lava above, or not attached to dripstone_block);
                        // only mutates if a fillable cauldron lies within 22 blocks below.
                        let cbits = &tables.cauldron_bits;
                        let has_c = section.maybe_has(|v| bit_is_set(cbits, v))
                            || (sec_idx > 0
                                && lc.chunk.sections[sec_idx - 1]
                                    .as_deref()
                                    .is_some_and(|s| s.maybe_has(|v| bit_is_set(cbits, v))))
                            || (sec_idx > 1
                                && ly < 6
                                && lc.chunk.sections[sec_idx - 2]
                                    .as_deref()
                                    .is_some_and(|s| s.maybe_has(|v| bit_is_set(cbits, v))));
                        !has_c
                    }
                }
            }
        }
        RTF_SULFUR_STALACTITE => {
            let above = if ly < 15 {
                section.get_block(lx, ly + 1, lz)
            } else {
                lc.chunk.get_block(BlockPos::new(pos.x, pos.y + 1, pos.z))
            };
            tables.sulfur_block != Some(above.block())
        }
        RTF_LAVA => {
            if fire_spread_radius == 0 {
                true
            } else {
                // Exact `fire::can_spread_fire_around` distance check against the L1
                // non-spectator player slice before touching any chunk/section palettes.
                let player_in_range = if fire_spread_radius < 0 {
                    true
                } else if player_xyz.is_empty() {
                    false
                } else {
                    let r = fire_spread_radius as f64;
                    let py = pos.y as f64;
                    if py < min_py - r || py > max_py + r {
                        false
                    } else {
                        let px = pos.x as f64;
                        let pz = pos.z as f64;
                        let r_sq = r * r;
                        player_xyz.iter().any(|p| {
                            let dx = p[0] - px;
                            let dy = p[1] - py;
                            let dz = p[2] - pz;
                            dx * dx + dy * dy + dz * dz < r_sq
                        })
                    }
                };
                if !player_in_range {
                    true
                } else {
                    let sec_has_ign =
                        |s: &mc_world::section::Section| s.maybe_has(|v| bit_is_set(ignited_bits, v));
                    let mut any_ign = sec_has_ign(section);
                    let need_up = ly >= 13;
                    if !any_ign && need_up {
                        if let Some(up_sec) =
                            lc.chunk.sections.get(sec_idx + 1).and_then(|s| s.as_deref())
                        {
                            any_ign = sec_has_ign(up_sec);
                        }
                    }
                    if !any_ign && (lx < 3 || lx > 12 || lz < 3 || lz > 12) {
                        let dx_min = if lx < 3 { -1 } else { 0 };
                        let dx_max = if lx > 12 { 1 } else { 0 };
                        let dz_min = if lz < 3 { -1 } else { 0 };
                        let dz_max = if lz > 12 { 1 } else { 0 };
                        let base_cp = lc.chunk.pos;
                        'nbr: for dcx in dx_min..=dx_max {
                            for dcz in dz_min..=dz_max {
                                if dcx == 0 && dcz == 0 {
                                    continue;
                                }
                                let ncp = ChunkPos::new(base_cp.x + dcx, base_cp.z + dcz);
                                if let Some(nlc) = world.chunk(ncp) {
                                    if let Some(ns) =
                                        nlc.chunk.sections.get(sec_idx).and_then(|s| s.as_deref())
                                    {
                                        if sec_has_ign(ns) {
                                            any_ign = true;
                                            break 'nbr;
                                        }
                                    }
                                    if need_up {
                                        if let Some(ns) = nlc
                                            .chunk
                                            .sections
                                            .get(sec_idx + 1)
                                            .and_then(|s| s.as_deref())
                                        {
                                            if sec_has_ign(ns) {
                                                any_ign = true;
                                                break 'nbr;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    !any_ign
                }
            }
        }
        _ => false,
    };
    if !is_noop {
        hits.push((pos, state_hit));
    }
}

/// The fluid named `name` (`minecraft:water`, `minecraft:flowing_lava`, …), if this build has it.
fn fluid_from_name(name: &str) -> Option<crate::fluid::FluidKind> {
    use crate::fluid::FluidKind;
    match name {
        "minecraft:water" | "minecraft:flowing_water" => Some(FluidKind::WATER),
        "minecraft:lava" | "minecraft:flowing_lava" => Some(FluidKind::LAVA),
        _ => [FluidKind::WATER, FluidKind::LAVA]
            .into_iter()
            .find(|f| f.name() == Some(name)),
    }
}

/// Block/tick flag constants live in `crate::update::flags`.

/// `MinecraftServer`/`ServerLevel` max ticks processed per tick
/// (`ServerLevel.tick` passes 65536).
pub const MAX_TICKS_PER_TICK: usize = 65536;

// ---------------------------------------------------------------------------
// ScheduledTick + per-chunk container
// ---------------------------------------------------------------------------

/// `ScheduledTick<T>` record — `type` is `K` (`Block` or `fluid::FluidKind`).
#[derive(Clone, Copy, Debug)]
struct Sched<K> {
    pos: BlockPos,
    key: K,
    trigger: i64,
    /// `TickPriority` value (-3..=3, NORMAL=0); lower runs first.
    priority: i32,
    /// `subTickOrder` — monotonic `Level.nextSubTickCount()`.
    sub: i64,
}

impl<K: Eq> PartialEq for Sched<K> {
    fn eq(&self, o: &Self) -> bool {
        (self.trigger, self.priority, self.sub) == (o.trigger, o.priority, o.sub)
    }
}
impl<K: Eq> Eq for Sched<K> {}
impl<K: Eq> PartialOrd for Sched<K> {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl<K: Eq> Ord for Sched<K> {
    /// Min-heap over `DRAIN_ORDER` (triggerTick, priority, subTickOrder) —
    /// BinaryHeap is a max-heap, so invert.
    fn cmp(&self, o: &Self) -> Ordering {
        (o.trigger, o.priority, o.sub).cmp(&(self.trigger, self.priority, self.sub))
    }
}

/// Heap entry for `containersToTick` — ordered by the container's head tick
/// via `INTRA_TICK_DRAIN_ORDER` (priority, subTickOrder). Stores a snapshot
/// of the head's ordering keys + the chunk pos.
#[derive(Clone, Copy, Debug)]
struct ContainerHead {
    priority: i32,
    sub: i64,
    chunk: ChunkPos,
}
impl PartialEq for ContainerHead {
    fn eq(&self, o: &Self) -> bool {
        (self.priority, self.sub) == (o.priority, o.sub)
    }
}
impl Eq for ContainerHead {}
impl PartialOrd for ContainerHead {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for ContainerHead {
    fn cmp(&self, o: &Self) -> Ordering {
        (o.priority, o.sub).cmp(&(self.priority, self.sub))
    }
}

/// `LevelChunkTicks<T>` — priority queue + `ticksPerPosition` dedup set
/// (UNIQUE_TICK_HASH = (pos, type)).
pub(crate) struct ChunkTicks<K> {
    // Sparse: ordinary chunks never allocate an extension map or widen heap entries.
    extra: Option<Box<FxHashMap<(BlockPos, K), std::sync::Arc<mc_nbt::Compound>>>>,
    // NB: manual Default impl below (K: Default not required — an empty queue needs no K).
    queue: BinaryHeap<Sched<K>>,
    /// (pos, key) pairs currently queued (vanilla removes on poll).
    scheduled: FxHashSet<(BlockPos, K)>,
}

impl<K> Default for ChunkTicks<K> {
    fn default() -> Self {
        Self { queue: BinaryHeap::new(), scheduled: FxHashSet::default(), extra: None }
    }
}

/// The saved half of vanilla's per-chunk `ticksPerPosition` set. A resident
/// chunk that has not started ticking keeps its typed keys here, so replay,
/// neighbour updates and `/clone` all reserve and query them in O(1).
/// `LevelChunkTicks`.
#[derive(Default)]
pub(crate) struct PendingTickKeys {
    blocks: FxHashSet<(BlockPos, Block)>,
    fluids: FxHashSet<(BlockPos, crate::fluid::FluidKind)>,
}

impl PendingTickKeys {
    /// Resolve each saved name once, when the chunk becomes resident. Unknown
    /// names are ignored exactly as `TickQueues::unpack` ignores them.
    pub(crate) fn from_saved(blocks: &[SavedTick], fluids: &[SavedTick]) -> Self {
        Self::from_names(blocks, fluids, Block::from_name, fluid_from_name)
    }

    fn from_names(
        blocks: &[SavedTick],
        fluids: &[SavedTick],
        mut block_from_name: impl FnMut(&str) -> Option<Block>,
        mut fluid_from_name: impl FnMut(&str) -> Option<crate::fluid::FluidKind>,
    ) -> Self {
        let mut keys = Self::default();
        keys.blocks.extend(blocks.iter().filter_map(|t| {
            block_from_name(&t.name).map(|block| (t.pos, block))
        }));
        keys.fluids.extend(fluids.iter().filter_map(|t| {
            fluid_from_name(&t.name).map(|fluid| (t.pos, fluid))
        }));
        keys
    }

    pub(crate) fn has_block(&self, pos: BlockPos, block: Block) -> bool {
        self.blocks.contains(&(pos, block))
    }

    pub(crate) fn has_fluid(&self, pos: BlockPos, fluid: crate::fluid::FluidKind) -> bool {
        self.fluids.contains(&(pos, fluid))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.blocks.is_empty() && self.fluids.is_empty()
    }
}

/// The key of a scheduled tick handed to [`crate::access::LevelAccess::scheduled_tick_runs`]: a block or a fluid type.
pub enum RunKey {
    Block(Block),
    Fluid(crate::fluid::FluidKind),
}

/// `LevelTicks<T>` — all containers + scheduling bookkeeping.
pub struct TickQueues<K> {
    /// `allContainers` — the chunks that have had a tick scheduled while loaded. A chunk's container
    /// leaves with the chunk ([`Self::remove_container`]), as in vanilla.
    containers: FxHashMap<ChunkPos, ChunkTicks<K>>,
    /// `nextTickForContainer` — next trigger tick per chunk.
    next_tick_for: FxHashMap<ChunkPos, i64>,
    /// Min-heap of `(next_trigger_tick, chunk)` for O(1) `has_due` and O(due) collection
    /// (lazy deletion against `next_tick_for`).
    due_heap: BinaryHeap<Reverse<(i64, ChunkPos)>>,
    /// `containersToTick` — merge queue for this tick's collect phase.
    containers_to_tick: BinaryHeap<ContainerHead>,
    /// `toRunThisTick` — collection output, drained FIFO by `run`; each entry keeps its drain-order fields.
    to_run: std::collections::VecDeque<Sched<K>>,
    /// Due chunks whose `next_tick_for <= now` that were untickable at `parked_epoch`.
    /// Parked out of `due_heap` so steady-state ticks with thousands of view-only chunks
    /// stay O(1) instead of popping and re-pushing every view-only chunk every tick.
    parked_untickable: FxHashMap<ChunkPos, i64>,
    /// `World::tickable_epoch` when `parked_untickable` was last checked.
    parked_epoch: u64,
}

impl<K: Copy + Eq + std::hash::Hash> Default for TickQueues<K> {
    fn default() -> Self {
        Self {
            containers: FxHashMap::default(),
            next_tick_for: FxHashMap::default(),
            due_heap: BinaryHeap::new(),
            containers_to_tick: BinaryHeap::new(),
            to_run: std::collections::VecDeque::new(),
            parked_untickable: FxHashMap::default(),
            parked_epoch: 0,
        }
    }
}

impl<K: Copy + Eq + std::hash::Hash> TickQueues<K> {
    #[inline]
    fn record_next_tick(&mut self, cp: ChunkPos, trigger: i64) {
        self.next_tick_for.insert(cp, trigger);
        self.parked_untickable.remove(&cp);
        self.due_heap.push(Reverse((trigger, cp)));
    }

    fn schedule(&mut self, tick: Sched<K>, loaded: bool) -> bool {
        self.schedule_with_extra(tick, loaded, None)
    }

    fn schedule_with_extra(&mut self, tick: Sched<K>, loaded: bool, extra: Option<&std::sync::Arc<mc_nbt::Compound>>) -> bool {
        let cp = ChunkPos::new(tick.pos.x >> 4, tick.pos.z >> 4);
        let container = match self.containers.get_mut(&cp) {
            Some(c) => c,
            None => {
                if !loaded {
                    return false;
                }
                self.containers.insert(cp, ChunkTicks::default());
                self.containers.get_mut(&cp).unwrap()
            }
        };
        if container.scheduled.insert((tick.pos, tick.key)) {
            if let Some(extra) = extra {
                container.extra.get_or_insert_with(Default::default).insert((tick.pos, tick.key), extra.clone());
            }
            container.queue.push(tick);
            // `chunkScheduleUpdater`: refresh the container's scheduling key
            // when the new tick became the head.
            if container.queue.peek().is_some_and(|h| {
                h.trigger == tick.trigger && h.priority == tick.priority && h.sub == tick.sub
            }) {
                self.record_next_tick(cp, tick.trigger);
            }
            true
        } else {
            false
        }
    }

    #[inline]
    fn has_chunk_ticks(&self, cp: ChunkPos) -> bool {
        self.containers.get(&cp).is_some_and(|c| !c.queue.is_empty())
    }

    /// `LevelChunkTicks` and
    /// `SavedTick`: saved ticks keep their
    /// priority and sort ahead of live ticks when their trigger and priority tie.
    fn unpack(&mut self, now: i64, pending: &[SavedTick], key: impl Fn(&str) -> Option<K>) {
        let base = -(pending.len() as i64);
        for (i, t) in pending.iter().enumerate() {
            let Some(key) = key(&t.name) else {
                tracing::warn!(name = %t.name, pos = ?t.pos, "discarded unregistered scheduled tick");
                continue;
            };
            self.schedule_with_extra(
                Sched {
                    pos: t.pos,
                    key,
                    trigger: now.wrapping_add(t.delay as i64),
                    priority: t.priority,
                    sub: base + i as i64,
                },
                true,
                t.extra.as_ref(),
            );
        }
    }

    /// `LevelTicks.removeContainer` (`LevelTicks`): the chunk's container and its
    /// `nextTickForContainer` entry leave the level. A head still in this tick's merge queue is
    /// skipped by `collect` (it looks the container up).
    fn remove_container(&mut self, cp: ChunkPos) {
        self.containers.remove(&cp);
        self.next_tick_for.remove(&cp);
        self.parked_untickable.remove(&cp);
    }

    /// `hasScheduledTick` — used by callers like fire spread guards.
    pub fn has_scheduled(&self, pos: BlockPos, key: K) -> bool {
        let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
        self.containers
            .get(&cp)
            .is_some_and(|c| c.scheduled.contains(&(pos, key)))
    }

    /// `LevelTicks.willTickThisTick` (`LevelTicks`): whether the
    /// entry is still in this tick's batch and not yet polled. The polled
    /// entry is popped before its tick runs, so it reports false.
    pub fn will_tick_this_tick(&self, pos: BlockPos, key: K) -> bool
    where
        K: PartialEq,
    {
        self.to_run.iter().any(|t| t.pos == pos && t.key == key)
    }

    /// True when at least one chunk container has a scheduled tick due at or before `now`.
    /// O(1) amortized via `due_heap` (lazily discards stale heap entries).
    #[inline]
    fn has_due(&mut self, now: i64) -> bool {
        while let Some(&Reverse((next, cp))) = self.due_heap.peek() {
            if self.next_tick_for.get(&cp).copied() != Some(next) {
                self.due_heap.pop();
                continue;
            }
            return next <= now;
        }
        false
    }

    /// True when any due chunks are parked waiting for residency/ticket changes.
    #[inline]
    fn has_parked(&self) -> bool {
        !self.parked_untickable.is_empty()
    }

    /// Re-insert all parked chunks into `due_heap` (used by unfiltered parity ticks).
    fn wake_all_parked(&mut self) {
        if self.parked_untickable.is_empty() {
            return;
        }
        for (cp, trigger) in self.parked_untickable.drain() {
            if self.next_tick_for.get(&cp).copied() == Some(trigger) {
                self.due_heap.push(Reverse((trigger, cp)));
            }
        }
        self.parked_epoch = 0;
    }

    /// Wake only the parked chunks that are now tickable after `tickable_epoch` changed.
    fn wake_tickable_parked(&mut self, newly_tickable: &[ChunkPos], epoch: u64) {
        for &cp in newly_tickable {
            if let Some(trigger) = self.parked_untickable.remove(&cp) {
                if self.next_tick_for.get(&cp).copied() == Some(trigger) {
                    self.due_heap.push(Reverse((trigger, cp)));
                }
            }
        }
        self.parked_epoch = epoch;
    }

    /// Pop all due `(next, cp)` entries from `due_heap` whose recorded `next_tick_for` is still valid.
    /// Does NOT re-push them: the caller partitions into tickable (fed to [`Self::collect_ready`])
    /// and untickable (parked in [`Self::parked_untickable`]).
    fn pop_due_chunks(&mut self, now: i64, out: &mut Vec<(i64, ChunkPos)>) {
        out.clear();
        while let Some(&Reverse((next, cp))) = self.due_heap.peek() {
            if next > now {
                break;
            }
            self.due_heap.pop();
            if self.next_tick_for.get(&cp).copied() == Some(next) {
                out.push((next, cp));
            }
        }
    }

    /// Collect due ticks from an already-filtered list of tickable due chunks (single pass,
    /// zero redundant `due_heap` pop/push and zero `FxHashSet` allocation).
    #[inline(never)]
    fn collect_ready(&mut self, now: i64, cap: usize, tickable_due: &[ChunkPos]) {
        for &cp in tickable_due {
            match self.containers.get(&cp).and_then(|c| c.queue.peek()) {
                None => {
                    self.next_tick_for.remove(&cp);
                }
                Some(head) if head.trigger > now => {
                    self.record_next_tick(cp, head.trigger);
                }
                Some(head) => {
                    self.next_tick_for.remove(&cp);
                    self.containers_to_tick.push(ContainerHead {
                        priority: head.priority,
                        sub: head.sub,
                        chunk: cp,
                    });
                }
            }
        }
        self.drain_containers_to_tick(now, cap);
    }

    /// `LevelTicks.tick` collect half: pull every due tick (respecting the
    /// per-tick cap and the per-chunk eligibility check) into `to_run`.
    /// `tickable` = `isPositionTickingWithEntitiesLoaded`.
    #[inline(always)]
    fn collect(&mut self, now: i64, cap: usize, tickable: impl Fn(ChunkPos) -> bool) {
        self.collect_dyn(now, cap, &tickable);
    }

    #[inline(never)]
    fn collect_dyn(&mut self, now: i64, cap: usize, tickable: &dyn Fn(ChunkPos) -> bool) {
        // sortContainersToTick: pop only due containers from `due_heap` in O(due log C).
        let mut deferred: Vec<(i64, ChunkPos)> = Vec::new();
        while let Some(&Reverse((next, cp))) = self.due_heap.peek() {
            if next > now {
                break;
            }
            self.due_heap.pop();
            if self.next_tick_for.get(&cp).copied() != Some(next) {
                continue;
            }
            match self.containers.get(&cp).and_then(|c| c.queue.peek()) {
                None => {
                    self.next_tick_for.remove(&cp);
                }
                Some(head) if head.trigger > now => {
                    self.record_next_tick(cp, head.trigger);
                }
                Some(head) => {
                    if tickable(cp) {
                        self.next_tick_for.remove(&cp);
                        self.containers_to_tick.push(ContainerHead {
                            priority: head.priority,
                            sub: head.sub,
                            chunk: cp,
                        });
                    } else {
                        deferred.push((next, cp));
                    }
                }
            }
        }
        for entry in deferred {
            self.due_heap.push(Reverse(entry));
        }

        self.drain_containers_to_tick(now, cap);
    }

    fn drain_containers_to_tick(&mut self, now: i64, cap: usize) {
        // drainContainers: merge the per-chunk queues in
        // INTRA_TICK_DRAIN_ORDER.
        while self.to_run.len() < cap {
            let Some(head) = self.containers_to_tick.pop() else {
                break;
            };
            let cp = head.chunk;
            let Some(container) = self.containers.get_mut(&cp) else {
                continue;
            };
            // Defer removing this visit's ticks from `scheduled` until the
            // visit ends: nothing in the visit reads the set, and no tick can
            // be re-scheduled during collection. The set mirrors the queue
            // one-to-one, so a visit that empties the queue can drop the
            // whole set with one `clear` instead of hashing every popped
            // (pos, key) back out of it.
            let run_start = self.to_run.len();
            if let Some(tick) = container.queue.pop() {
                self.to_run.push_back(tick);
            }

            // drainFromCurrentContainer: keep draining while the current
            // head is still due and not worse than the next container's head.
            loop {
                if self.to_run.len() >= cap {
                    break;
                }
                let Some(next_cur) = container.queue.peek() else {
                    break;
                };
                if next_cur.trigger > now {
                    break;
                }
                if let Some(next_best) = self.containers_to_tick.peek() {
                    if (next_cur.priority, next_cur.sub) > (next_best.priority, next_best.sub) {
                        break;
                    }
                }
                let tick = container.queue.pop().unwrap();
                self.to_run.push_back(tick);
            }

            // Clearing a hash set also touches empty buckets. A chunk that
            // once had a huge backlog may now have just one due tick. Limit
            // the bulk reset to roughly one control group per drained key.
            let drained = self.to_run.len() - run_start;
            if let Some(extra) = &mut container.extra {
                for tick in self.to_run.range(run_start..) {
                    extra.remove(&(tick.pos, tick.key));
                }
                if extra.is_empty() {
                    container.extra = None;
                }
            }
            if container.queue.is_empty() && container.scheduled.capacity() <= drained * 16 {
                container.scheduled.clear();
            } else {
                for tick in self.to_run.range(run_start..) {
                    container.scheduled.remove(&(tick.pos, tick.key));
                }
            }

            // Requeue or reschedule the container by its new head.
            if let Some(next) = container.queue.peek() {
                if next.trigger <= now && self.to_run.len() < cap {
                    self.containers_to_tick.push(ContainerHead {
                        priority: next.priority,
                        sub: next.sub,
                        chunk: cp,
                    });
                } else {
                    let trigger = next.trigger;
                    self.next_tick_for.insert(cp, trigger);
                    self.due_heap.push(Reverse((trigger, cp)));
                }
            }
        }

        // rescheduleLeftoverContainers.
        while let Some(head) = self.containers_to_tick.pop() {
            if let Some(next) = self.containers.get(&head.chunk).and_then(|c| c.queue.peek()) {
                self.record_next_tick(head.chunk, next.trigger);
            }
        }
    }

    /// The scheduled ticks inside the inclusive box — the read half of
    /// `LevelTicks.copyAreaFrom` (`LevelTicks`), which collects
    /// `alreadyRunThisTick` + `toRunThisTick` + every container's `getAll()`
    /// and filters by `area.isInside(tick.pos())`. Returns
    /// `(pos, key, trigger, priority, sub_tick)` in queue order.
    pub fn ticks_in_area(&self, min: BlockPos, max: BlockPos) -> Vec<(BlockPos, K, i64, i32, i64)> {
        let inside = |p: &BlockPos| {
            p.x >= min.x && p.x <= max.x && p.y >= min.y && p.y <= max.y && p.z >= min.z && p.z <= max.z
        };
        let mut out = Vec::new();
        let mut cps: Vec<ChunkPos> = self
            .containers
            .iter()
            .filter(|(cp, _)| {
                let cx0 = cp.x << 4;
                let cz0 = cp.z << 4;
                !(cx0 > max.x || cx0 + 15 < min.x || cz0 > max.z || cz0 + 15 < min.z)
            })
            .map(|(cp, _)| *cp)
            .collect();
        // Container order has no gameplay meaning (`forContainersInArea` walks
        // a map); sort so a copy replays identically run to run.
        cps.sort();
        for cp in cps {
            let container = &self.containers[&cp];
            for tick in container.queue.iter() {
                if inside(&tick.pos) {
                    out.push((tick.pos, tick.key, tick.trigger, tick.priority, tick.sub));
                }
            }
        }
        // `toRunThisTick` (the collection buffer) carries no trigger tick of
        // its own; vanilla copies it through `alreadyRunThisTick`/`toRunThisTick`
        // streams too. Our drain consumes the buffer inside the same tick, so
        // only the containers hold copies.
        out
    }

    /// The queued ticks of chunk `cp` written into `out` in place, in vanilla's sub-tick order. An entry whose name,
    /// position and priority are unchanged keeps its `String` and only takes the new delay. `name` is `None` for a
    /// tick that is not saved. The output entries are reused; ordering the heap's entries allocates only on save.
    ///
    /// `LevelChunkTicks.pack` (`LevelChunkTicks`) copies the queue and sorts it
    /// with `SUB_TICK_ORDERING` (`LevelChunkTicks`), which compares only `ScheduledTick.subTickOrder`.
    fn saved_into(
        &self,
        cp: ChunkPos,
        now: i64,
        out: &mut Vec<SavedTick>,
        prefix_len: usize,
        name: impl Fn(K) -> Option<&'static str>,
    ) {
        let mut n = prefix_len;
        if let Some(c) = self.containers.get(&cp) {
            let mut ordered: Vec<_> = c.queue.iter().collect();
            ordered.sort_unstable_by(|a, b| a.sub.cmp(&b.sub));
            for t in ordered {
                let Some(name) = name(t.key) else { continue };
                let delay = (t.trigger - now) as i32;
                let extra = c.extra.as_ref().and_then(|m| m.get(&(t.pos, t.key))).cloned();
                match out.get_mut(n) {
                    Some(e) => {
                        if e.name != name {
                            e.name.clear();
                            e.name.push_str(name);
                        }
                        e.pos = t.pos;
                        e.delay = delay;
                        e.priority = t.priority;
                        e.extra = extra;
                    }
                    None => out.push(SavedTick { name: name.to_string(), pos: t.pos, delay, priority: t.priority, extra }),
                }
                n += 1;
            }
        }
        out.truncate(n);
    }

    /// The chunks whose container holds a queued tick.
    pub fn chunks_with_ticks(&self) -> Vec<ChunkPos> {
        self.containers.iter().filter(|(_, c)| !c.queue.is_empty()).map(|(cp, _)| *cp).collect()
    }

    /// Remove and return `cp`'s container (if present) for disjoint parallel offline replay.
    pub(crate) fn take_chunk_container(&mut self, cp: ChunkPos) -> Option<ChunkTicks<K>> {
        self.next_tick_for.remove(&cp);
        self.parked_untickable.remove(&cp);
        self.containers.remove(&cp)
    }

    /// Restore a container moved out by [`Self::take_chunk_container`].
    pub(crate) fn insert_chunk_container(&mut self, cp: ChunkPos, container: ChunkTicks<K>) {
        if container.queue.is_empty() {
            self.containers.remove(&cp);
            self.next_tick_for.remove(&cp);
            self.parked_untickable.remove(&cp);
            return;
        }
        let next = container.queue.peek().map(|t| t.trigger);
        self.containers.insert(cp, container);
        if let Some(trigger) = next {
            self.record_next_tick(cp, trigger);
        }
    }

    /// `LevelTicks`:
    /// every copied tick is re-scheduled at `pos + offset` with its original
    /// trigger tick and priority, and a sub-tick order shifted past the
    /// area's sub-tick range so the copies run after the originals.
    pub fn add_copied_ticks(
        &mut self,
        ticks: Vec<(BlockPos, K, i64, i32, i64)>,
        offset: (i32, i32, i32),
        _now: i64,
        mut reserved: impl FnMut(BlockPos, K) -> bool,
    ) {
        let (min_sub, max_sub) = ticks
            .iter()
            .fold((i64::MAX, i64::MIN), |(lo, hi), t| (lo.min(t.4), hi.max(t.4)));
        if ticks.is_empty() {
            return;
        }
        for (pos, key, trigger, priority, sub) in ticks {
            let shifted = sub - min_sub + max_sub + 1;
            let pos = BlockPos::new(pos.x + offset.0, pos.y + offset.1, pos.z + offset.2);
            // A not-yet-unpacked saved tick owns the same `(pos, type)` key
            // (`LevelChunkTicks`); copying must not displace it.
            if reserved(pos, key) {
                continue;
            }
            // `schedule` treats an absent container as "chunk not loaded" and
            // drops the tick; a copy destination is loaded by construction
            // (`/clone` checked both boxes), so create the container.
            let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
            self.containers.entry(cp).or_default();
            let tick = Sched { pos, key, trigger, priority, sub: shifted };
            self.schedule(tick, true);
        }
    }

    /// `LevelTicks.clearArea` — drop all scheduled ticks inside the box
    /// (`/fill` uses this; keeps both queue and dedup set consistent by
    /// rebuilding the small per-chunk heaps).
    pub fn clear_area(&mut self, min: BlockPos, max: BlockPos) {
        for (cp, container) in self.containers.iter_mut() {
            let cx0 = cp.x << 4;
            let cz0 = cp.z << 4;
            if cx0 > max.x || cx0 + 15 < min.x || cz0 > max.z || cz0 + 15 < min.z {
                continue;
            }
            let inside = |p: &BlockPos| {
                p.x >= min.x && p.x <= max.x && p.y >= min.y && p.y <= max.y && p.z >= min.z
                    && p.z <= max.z
            };
            let kept: Vec<Sched<K>> = container.queue.drain().filter(|t| !inside(&t.pos)).collect();
            container.queue = BinaryHeap::from(kept);
            container.scheduled.retain(|(p, _)| !inside(p));
            if let Some(extra) = &mut container.extra {
                extra.retain(|(p, _), _| !inside(p));
                if extra.is_empty() {
                    container.extra = None;
                }
            }
            match container.queue.peek() {
                Some(head) => {
                    let trigger = head.trigger;
                    self.next_tick_for.insert(*cp, trigger);
                    self.parked_untickable.remove(cp);
                    self.due_heap.push(Reverse((trigger, *cp)));
                }
                None => {
                    self.next_tick_for.remove(cp);
                    self.parked_untickable.remove(cp);
                }
            }
        }
    }
    /// True when no tick is pending anywhere — a loaded chunk's container stays allocated
    /// after draining (like vanilla's `allContainers`), so "scheduled"
    /// means a non-empty per-chunk queue or a not-yet-drained `to_run`.
    pub fn is_empty(&self) -> bool {
        self.to_run.is_empty()
            && self.containers.values().all(|c| c.queue.is_empty())
    }

    /// Deterministic byte digest of the queue state (containers + heads +
    /// pending run list) — the `level_parallel` determinism test compares
    /// per-level hashes across a sequential and a threaded run. Iteration
    /// order is `FxHashMap`/`BinaryHeap` order, which is a pure function of
    /// the insertion sequence (no random seed), so identical histories
    /// digest identically. `K` is written as its 4-byte `Hash`-stable tag
    /// via `std::hash::Hasher` on a fixed `DefaultHasher`-free path: the
    /// caller supplies `key_bytes`.
    pub fn digest_into(&self, out: &mut Vec<u8>, mut key_bytes: impl FnMut(&K, &mut Vec<u8>)) {
        let mut cps: Vec<&ChunkPos> = self.containers.keys().collect();
        cps.sort_by_key(|c| (c.x, c.z));
        for cp in cps {
            let c = &self.containers[cp];
            out.extend_from_slice(&cp.x.to_le_bytes());
            out.extend_from_slice(&cp.z.to_le_bytes());
            if let Some(next) = self.next_tick_for.get(cp) {
                out.extend_from_slice(&next.to_le_bytes());
            }
            // Heap iteration order is deterministic for identical contents;
            // sort anyway so the digest is order-independent.
            let mut entries: Vec<(i32, i32, i32, i64, i32, i64, Vec<u8>)> = c
                .queue
                .iter()
                .map(|t| {
                    let mut kb = Vec::new();
                    key_bytes(&t.key, &mut kb);
                    (t.pos.x, t.pos.y, t.pos.z, t.trigger, t.priority, t.sub, kb)
                })
                .collect();
            entries.sort();
            for (x, y, z, trigger, priority, sub, kb) in entries {
                out.extend_from_slice(&x.to_le_bytes());
                out.extend_from_slice(&y.to_le_bytes());
                out.extend_from_slice(&z.to_le_bytes());
                out.extend_from_slice(&trigger.to_le_bytes());
                out.extend_from_slice(&priority.to_le_bytes());
                out.extend_from_slice(&sub.to_le_bytes());
                out.extend_from_slice(&kb);
            }
        }
        for t in &self.to_run {
            out.extend_from_slice(&t.pos.x.to_le_bytes());
            out.extend_from_slice(&t.pos.y.to_le_bytes());
            out.extend_from_slice(&t.pos.z.to_le_bytes());
            key_bytes(&t.key, out);
        }
        for h in self.containers_to_tick.iter() {
            out.extend_from_slice(&h.chunk.x.to_le_bytes());
            out.extend_from_slice(&h.chunk.z.to_le_bytes());
            out.extend_from_slice(&h.priority.to_le_bytes());
            out.extend_from_slice(&h.sub.to_le_bytes());
        }
    }
}


// ---------------------------------------------------------------------------
// WorldTicks — Server-owned state
// ---------------------------------------------------------------------------

/// All scheduled-tick + random-tick state (`ServerLevel.blockTicks` /
/// `fluidTicks`, `Level.random`, `Level.randValue`, `subTickCount`,
/// `getGameTime`).
pub struct WorldTicks {
    pub blocks: TickQueues<Block>,
    pub fluids: TickQueues<crate::fluid::FluidKind>,
    /// `Level.random` — `RandomSource.create()` (LegacyRandomSource).
    pub random: LegacyRandomSource,
    /// `Level.randValue` — the `*3 + 1013904223` LCG feeding
    /// `getBlockRandomPos`.
    rand_value: i32,
    /// `Level.subTickCount` — `nextSubTickCount()` monotone counter.
    sub_tick: i64,
    /// `LevelData.getGameTime` — incremented once per server tick before
    /// scheduled ticks drain (`ServerLevel.tickTime`).
    game_time: i64,
    /// Base seed of this level's [`WorldTicks::game_rng`] streams — set at
    /// boot from the server's `rng_seed` (entropy when unset).
    game_seed: u64,
    /// Monotone stream index for [`WorldTicks::game_rng`].
    game_index: u64,
}

impl WorldTicks {
    pub fn new() -> Self {
        Self {
            blocks: TickQueues::default(),
            fluids: TickQueues::default(),
            // `RandomSupport.generateUniqueSeed` equivalent — entropy only,
            // bit-exactness across runs isn't required for gameplay RNG.
            random: LegacyRandomSource::new(rand::random::<i64>()),
            rand_value: rand::random::<i32>(),
            sub_tick: 0,
            game_time: 0,
            game_seed: rand::random::<u64>(),
            game_index: 0,
        }
    }

    /// `Level.getGameTime` (game time, not day time).
    pub fn game_time(&self) -> i64 {
        self.game_time
    }

    /// Seed the simulation clock before unpacking relative scheduled delays.
    pub fn set_game_time(&mut self, time: i64) {
        self.game_time = time;
    }

    /// Seeded constructor for determinism tests — same streams as
    /// [`WorldTicks::new`] but with caller-chosen seeds (production keeps
    /// the entropy-seeded `new`).
    pub fn with_seed(random_seed: i64, rand_value_seed: i32) -> Self {
        Self {
            blocks: TickQueues::default(),
            fluids: TickQueues::default(),
            random: LegacyRandomSource::new(random_seed),
            rand_value: rand_value_seed,
            sub_tick: 0,
            game_time: 0,
            game_seed: random_seed as u64 ^ ((rand_value_seed as u64) << 32),
            game_index: 0,
        }
    }

    /// Deterministic [`WorldTicks::new`] for stream `index` of `base` —
    /// `Level.random`/`randValue` and the game-rng stream all derive from
    /// the same seed. `Server::new` calls this once per level with the
    /// resolved server seed (entropy when unset: `base` came from entropy).
    pub fn seeded(base: u64, index: u64) -> Self {
        let mut r = mc_random::GameRng::stream(base, index);
        Self {
            blocks: TickQueues::default(),
            fluids: TickQueues::default(),
            random: LegacyRandomSource::new(r.next_u64() as i64),
            rand_value: r.next_u64() as i32,
            sub_tick: 0,
            game_time: 0,
            game_seed: base,
            game_index: 0,
        }
    }

    /// Fresh gameplay RNG for this level's world sim (loot rolls, growth
    /// jitter — randomness that is not a port-exact vanilla stream). Stream
    /// `n` derives from the level's seed, so a seeded server replays the
    /// exact same draws.
    pub fn game_rng(&mut self) -> mc_random::GameRng {
        let index = self.game_index;
        self.game_index = index.wrapping_add(1);
        mc_random::GameRng::stream(self.game_seed, index)
    }

    /// Base seed of the [`WorldTicks::game_rng`] streams (the server's
    /// resolved `rng_base`) — for callers that seed their own derived
    /// stream (per-entity `Entity.random`) without drawing this counter.
    pub fn game_seed(&self) -> u64 {
        self.game_seed
    }

    /// Snapshot scalar clocks and RNG counters for zero-drop hot-restart handoff.
    pub fn snapshot_scalars(&self) -> (i64, i32, i64, u64, u64) {
        (
            self.game_time,
            self.rand_value,
            self.sub_tick,
            self.game_seed,
            self.game_index,
        )
    }

    /// Restore scalar clocks and RNG counters captured from a previous worker
    /// before unpacking live handoff chunk ticks.
    pub fn restore_scalars(
        &mut self,
        game_time: i64,
        rand_value: i32,
        sub_tick: i64,
        game_seed: u64,
        game_index: u64,
    ) {
        self.game_time = game_time;
        self.rand_value = rand_value;
        self.sub_tick = sub_tick;
        self.game_seed = game_seed;
        self.game_index = game_index;
    }

    /// Deterministic digest of the whole tick state — the `level_parallel`
    /// determinism test hashes this per level (see
    /// [`TickQueues::digest_into`]).
    pub fn digest_into(&self, out: &mut Vec<u8>) {
        self.blocks.digest_into(out, |k, o| o.extend_from_slice(&k.0.to_le_bytes()));
        self.fluids.digest_into(out, |k, o| o.extend_from_slice(&k.id().to_le_bytes()));
        out.extend_from_slice(&self.rand_value.to_le_bytes());
        out.extend_from_slice(&self.sub_tick.to_le_bytes());
        out.extend_from_slice(&self.game_time.to_le_bytes());
    }

    /// `LevelTicks.willTickThisTick` for block ticks (`LevelTicks`).
    pub fn block_tick_will_run(&self, pos: BlockPos, block: Block) -> bool {
        self.blocks.will_tick_this_tick(pos, block)
    }

    /// Unpack both saved lists at the current game time as the chunk starts ticking
    /// (`LevelChunk`).
    pub fn install_saved_ticks(&mut self, blocks: &[SavedTick], fluids: &[SavedTick]) {
        self.blocks.unpack(self.game_time, blocks, Block::from_name);
        self.fluids.unpack(self.game_time, fluids, fluid_from_name);
    }

    /// `LevelChunk.unregisterTickContainerFromLevel` (`LevelChunk`), called by
    /// `ServerLevel.unload` (`ServerLevel`): an unloading chunk takes its block and fluid tick
    /// containers out of the level. Its pending ticks stay in the chunk's saved lists (written by the save the unload
    /// queues, `World::queue_save`) and are installed again with their remaining delay when
    /// the chunk next starts ticking.
    ///
    /// Without this the containers of every chunk ever loaded stayed in the level: a pregenerated chunk nobody
    /// stands near never ticks, so its worldgen ticks were held for good (about 9 KB per chunk, 153 MB after
    /// 17,000 generated chunks; playtest row 44), and `collect` walked all of them every tick.
    pub fn remove_chunk(&mut self, cp: ChunkPos) {
        self.blocks.remove_container(cp);
        self.fluids.remove_container(cp);
    }

    /// The pending ticks of chunk `cp` as the chunk saves them (`SavedTick`, `t` = trigger tick - game time).
    pub fn saved_ticks_of(&self, cp: ChunkPos) -> (Vec<SavedTick>, Vec<SavedTick>) {
        let mut blocks = Vec::new();
        let mut fluids = Vec::new();
        self.saved_ticks_into(cp, &mut blocks, &mut fluids);
        (blocks, fluids)
    }

    /// [`Self::saved_ticks_of`] written into the given lists in place, replacing their previous contents.
    /// Returns whether either list holds a tick.
    pub fn saved_ticks_into(&self, cp: ChunkPos, blocks: &mut Vec<SavedTick>, fluids: &mut Vec<SavedTick>) -> bool {
        let now = self.game_time;
        self.blocks.saved_into(cp, now, blocks, 0, |key| Some(key.name()));
        self.fluids.saved_into(cp, now, fluids, 0, |key| key.name());
        !blocks.is_empty() || !fluids.is_empty()
    }

    /// Pack a chunk snapshot: keep any dormant saved ticks first, then append the live queue.
    /// `LevelChunkTicks`.
    pub fn append_saved_ticks_into(&self, cp: ChunkPos, blocks: &mut Vec<SavedTick>, fluids: &mut Vec<SavedTick>) {
        let now = self.game_time;
        let block_prefix = blocks.len();
        let fluid_prefix = fluids.len();
        self.blocks.saved_into(cp, now, blocks, block_prefix, |key| Some(key.name()));
        self.fluids.saved_into(cp, now, fluids, fluid_prefix, |key| key.name());
    }

    /// True when `cp` currently holds at least one queued block or fluid tick.
    #[inline]
    pub fn has_chunk_ticks(&self, cp: ChunkPos) -> bool {
        self.blocks.has_chunk_ticks(cp) || self.fluids.has_chunk_ticks(cp)
    }

    /// `ScheduledTickAccess.scheduleTick(pos, Block, delay, priority)` —
    /// builds + enqueues one `Sched` (`LevelAccessor.createTick` uses
    /// `getGameTime() + delay` as the trigger tick). `loaded` is the
    /// resident-chunk check the host performs (`LevelTicks.schedule`
    /// refuses unloaded chunks' first container). Returns `true` if a new
    /// tick entry was inserted.
    pub fn schedule_block(&mut self, pos: BlockPos, block: Block, delay: i32, priority: i32, loaded: bool) -> bool {
        let tick = Sched {
            pos,
            key: block,
            trigger: self.game_time.wrapping_add(delay as i64),
            priority,
            sub: self.sub_tick,
        };
        self.sub_tick += 1;
        self.blocks.schedule(tick, loaded)
    }

    /// `ScheduledTickAccess.scheduleTick(pos, Fluid, delay)` — NORMAL
    /// priority (vanilla never schedules fluids at another priority).
    /// Returns `true` if a new tick entry was inserted.
    pub fn schedule_fluid(&mut self, pos: BlockPos, fluid: crate::fluid::FluidKind, delay: i32, loaded: bool) -> bool {
        let tick = Sched {
            pos,
            key: fluid,
            trigger: self.game_time.wrapping_add(delay as i64),
            priority: 0,
            sub: self.sub_tick,
        };
        self.sub_tick += 1;
        self.fluids.schedule(tick, loaded)
    }
    /// `Level.getBlockRandomPos` — Level.
    pub fn block_random_pos(&mut self, xo: i32, yo: i32, zo: i32, y_mask: i32) -> BlockPos {
        block_random_pos(&mut self.rand_value, xo, yo, zo, y_mask)
    }
}

/// The position-only LCG has no dependency on `Level.random`. Keeping its
/// cursor local lets a read-only section walk run until the next callback.
#[inline]
fn block_random_pos(rand_value: &mut i32, xo: i32, yo: i32, zo: i32, y_mask: i32) -> BlockPos {
    *rand_value = rand_value.wrapping_mul(3).wrapping_add(1013904223);
    let val = *rand_value >> 2;
    BlockPos::new(
        xo.wrapping_add(val & 15),
        yo.wrapping_add((val >> 16) & y_mask),
        zo.wrapping_add((val >> 8) & 15),
    )
}

/// Snapshot of the chunks eligible for scheduled ticks this tick —
/// `isPositionTickingWithEntitiesLoaded` = resident **and** block-ticking.
/// Split out so `tick_level` can end the immutable borrow before the
/// `&mut world_ticks` collect phase.
///
/// The block-ticking half is the level's simulation ticket snapshot
/// (`World::tickets`, [`crate::tickets`]): `LevelTicks`' `tickCheck` is
/// `ServerLevel.isPositionTickingWithEntitiesLoaded`
/// (`ServerLevel`), whose `chunkSource.isPositionTicking` leads
/// with `shouldTickBlocksAt` = `DistanceManager.inBlockTickingRange`
/// (`ServerChunkCache`, `ServerLevel`).
///
/// "Resident" here means `ChunkStatus::Full` and not ring support
/// (`World::is_ticking`): a halo/undecorated chunk is accessible but never
/// reaches `prepareTickingChunk`, so vanilla's `forEachBlockTickingChunk`
/// (`ChunkMap`) skips it even when the ticket covers it.
/// Filter `candidates` down to the chunks currently eligible for scheduled
/// ticks (`isPositionTickingWithEntitiesLoaded` = resident `Full` and covered
/// by a block-ticking ticket). Only inspects the few chunks that actually have
/// a due scheduled tick rather than snapshotting every loaded chunk in the world.
/// Partition due `(trigger, ChunkPos)` candidates into tickable chunks (ready to drain)
/// and untickable chunks (parked until `World::tickable_epoch` changes).
fn partition_tickable_due(
    world: &crate::state::World,
    candidates: &[(i64, ChunkPos)],
    tickable_out: &mut Vec<ChunkPos>,
    parked_out: &mut Vec<(i64, ChunkPos)>,
) {
    tickable_out.clear();
    parked_out.clear();
    for &(trigger, cp) in candidates {
        if world.is_ticking(cp) && world.should_tick_blocks_at(cp) {
            tickable_out.push(cp);
        } else {
            parked_out.push((trigger, cp));
        }
    }
}

/// `Level.shouldTickBlocksAt(chunkPos)` — `DistanceManager
/// .inBlockTickingRange` (`ServerLevel`,
/// `DistanceManager`, `ChunkLevel`). A chunk is
/// block-ticking when a simulation ticket covers it: within
/// `simulation_distance + 1` chunks of a player (`PLAYER_SIMULATION` sits at
/// `31 − simulationDistance`, block ticking at level ≤ 32), on a
/// `/forceload`ed or plugin-pinned chunk, or in the dragon arena.
///
/// This replaced a per-call scan over the player list: the ticket snapshot is
/// built once per tick by the host (`Server::refresh_tickets`).
pub fn chunk_is_block_ticking(server: &impl LevelAccess, cp: ChunkPos) -> bool {
    server.world().should_tick_blocks_at(cp)
}

/// `ServerLevel.tick` block/fluid scheduled-tick section: `tickTime` +
/// `blockTicks.tick(tick, 65536, this::tickBlock)` then `fluidTicks`
/// (ServerLevel). Registered only with `scheduled_ticks`.
/// Returns the command-block positions whose scheduled tick is due: their
/// `tick` body needs the command dispatcher, so the host runs them
/// (`beichen-server`'s `gameplay::command_block`).
#[inline(always)]
pub fn tick_level_scheduled(server: &mut impl LevelAccess) -> Vec<BlockPos> {
    tick_level_scheduled_dyn(server)
}

/// Non-generic core of [`tick_level_scheduled`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn tick_level_scheduled_dyn(mut server: &mut dyn LevelAccess) -> Vec<BlockPos> {
    #[cfg(feature = "fleet-profile")]
    let _scheduled_guard =
        crate::tick_profile::Guard::new(crate::tick_profile::Phase::Scheduled);
    let server = &mut server;
    // `tickTime`: gameTime++ first — this tick's triggers see the new time.
    let now = server.world_ticks().game_time.wrapping_add(1);
    server.world_ticks_mut().game_time = now;
    server.world_mut().level_dat.game_time = now;

    let blocks_due_or_parked = {
        let wt = server.world_ticks_mut();
        wt.blocks.has_due(now) || wt.blocks.has_parked()
    };
    let fluids_due_or_parked = {
        let wt = server.world_ticks_mut();
        wt.fluids.has_due(now) || wt.fluids.has_parked()
    };
    if !blocks_due_or_parked && !fluids_due_or_parked {
        return Vec::new();
    }

    // `DistanceManager.runAllUpdates` happens before `LevelTicks.tick`
    // (`ServerChunkCache`): publish this tick's ticket levels
    // first, or a player that just moved would still see last tick's squares.
    {
        #[cfg(feature = "fleet-profile")]
        let _tickets_guard =
            crate::tick_profile::Guard::new(crate::tick_profile::Phase::Tickets);
        server.refresh_tickets();
    }

    let epoch = server.world().tickable_epoch;
    let mut host_ticks: Vec<BlockPos> = Vec::new();
    let mut candidates: Vec<(i64, ChunkPos)> = Vec::new();
    let mut tickable_due: Vec<ChunkPos> = Vec::new();
    let mut newly_parked: Vec<(i64, ChunkPos)> = Vec::new();

    if blocks_due_or_parked {
        #[cfg(feature = "fleet-profile")]
        let _block_collect_guard =
            crate::tick_profile::Guard::new(crate::tick_profile::Phase::BlockCollect);
        if server.world_ticks().blocks.has_parked()
            && server.world_ticks().blocks.parked_epoch != epoch
        {
            let world = server.world();
            tickable_due.clear();
            for &cp in server.world_ticks().blocks.parked_untickable.keys() {
                if world.is_ticking(cp) && world.should_tick_blocks_at(cp) {
                    tickable_due.push(cp);
                }
            }
            server
                .world_ticks_mut()
                .blocks
                .wake_tickable_parked(&tickable_due, epoch);
        }
        if server.world_ticks_mut().blocks.has_due(now) {
            server.world_ticks_mut().blocks.pop_due_chunks(now, &mut candidates);
            partition_tickable_due(
                server.world(),
                &candidates,
                &mut tickable_due,
                &mut newly_parked,
            );
            if !newly_parked.is_empty() {
                let b = &mut server.world_ticks_mut().blocks;
                for &(trigger, cp) in &newly_parked {
                    b.parked_untickable.insert(cp, trigger);
                }
                b.parked_epoch = epoch;
            }
            if !tickable_due.is_empty() {
                server
                    .world_ticks_mut()
                    .blocks
                    .collect_ready(now, MAX_TICKS_PER_TICK, &tickable_due);
                #[cfg(feature = "fleet-profile")]
                drop(_block_collect_guard);
                drain_block_ticks(*server, false, &mut host_ticks);
            }
        }
    }

    // Re-check fluids after block ticks in case a block tick scheduled a 0-delay
    // fluid tick for the current tick.
    let fluids_check = {
        let wt = server.world_ticks_mut();
        wt.fluids.has_due(now) || (wt.fluids.has_parked() && wt.fluids.parked_epoch != epoch)
    };
    if fluids_check {
        #[cfg(feature = "fleet-profile")]
        let _fluid_collect_guard =
            crate::tick_profile::Guard::new(crate::tick_profile::Phase::FluidCollect);
        let epoch_now = server.world().tickable_epoch;
        if server.world_ticks().fluids.has_parked()
            && server.world_ticks().fluids.parked_epoch != epoch_now
        {
            let world = server.world();
            tickable_due.clear();
            for &cp in server.world_ticks().fluids.parked_untickable.keys() {
                if world.is_ticking(cp) && world.should_tick_blocks_at(cp) {
                    tickable_due.push(cp);
                }
            }
            server
                .world_ticks_mut()
                .fluids
                .wake_tickable_parked(&tickable_due, epoch_now);
        }
        if server.world_ticks_mut().fluids.has_due(now) {
            server.world_ticks_mut().fluids.pop_due_chunks(now, &mut candidates);
            partition_tickable_due(
                server.world(),
                &candidates,
                &mut tickable_due,
                &mut newly_parked,
            );
            if !newly_parked.is_empty() {
                let f = &mut server.world_ticks_mut().fluids;
                for &(trigger, cp) in &newly_parked {
                    f.parked_untickable.insert(cp, trigger);
                }
                f.parked_epoch = epoch_now;
            }
            if !tickable_due.is_empty() {
                server
                    .world_ticks_mut()
                    .fluids
                    .collect_ready(now, MAX_TICKS_PER_TICK, &tickable_due);
                #[cfg(feature = "fleet-profile")]
                drop(_fluid_collect_guard);
                drain_fluid_ticks(*server);
            }
        }
    }
    host_ticks
}

/// Parity-driver variant of [`tick_level_scheduled`]: the same `tickTime` and
/// `blockTicks.tick(tick, 65536, …)` / `fluidTicks` drain with no ticket or
/// tickable-chunk gate, as `VanillaBlockUpdateOracle`'s `ticks` op runs it
/// (`VanillaBlockUpdateOracle`). Returns the command-block
/// positions that are due, as [`tick_level_scheduled`] does.
/// The empty command blocks and empty dispensers/droppers run inline, in drain order, as vanilla's single block queue
/// runs them; only a command or a dispenser with items comes back to the caller.
#[inline(always)]
pub fn tick_scheduled_unfiltered(server: &mut impl LevelAccess) -> Vec<BlockPos> {
    tick_scheduled_unfiltered_dyn(server)
}

/// Non-generic core of [`tick_scheduled_unfiltered`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn tick_scheduled_unfiltered_dyn(mut server: &mut dyn LevelAccess) -> Vec<BlockPos> {
    let server = &mut server;
    let now = server.world_ticks().game_time.wrapping_add(1);
    server.world_ticks_mut().game_time = now;
    server.world_mut().level_dat.game_time = now;

    let mut host_ticks: Vec<BlockPos> = Vec::new();
    server.world_ticks_mut().blocks.wake_all_parked();
    if server.world_ticks_mut().blocks.has_due(now) {
        server
            .world_ticks_mut()
            .blocks
            .collect(now, MAX_TICKS_PER_TICK, |_| true);
        drain_block_ticks(*server, true, &mut host_ticks);
    }
    server.world_ticks_mut().fluids.wake_all_parked();
    if server.world_ticks_mut().fluids.has_due(now) {
        server
            .world_ticks_mut()
            .fluids
            .collect(now, MAX_TICKS_PER_TICK, |_| true);
        drain_fluid_ticks(*server);
    }
    host_ticks
}

#[inline(never)]
fn drain_block_ticks(
    mut server: &mut dyn LevelAccess,
    inline_empty_hosts: bool,
    host_ticks: &mut Vec<BlockPos>,
) {
    #[cfg(feature = "fleet-profile")]
    let _drain_guard =
        crate::tick_profile::Guard::new(crate::tick_profile::Phase::BlockDrain);
    let server = &mut server;
    while let Some(run) = server.world_ticks_mut().blocks.to_run.pop_front() {
        let (pos, block) = (run.pos, run.key);
        #[cfg(feature = "fleet-profile")]
        let _kind = crate::tick_profile::BlockGuard::new(block);
        server.scheduled_tick_runs(pos, RunKey::Block(block), run.trigger, run.priority);
        crate::probe::set_pos(pos);
        // `CommandBlock.tick` (`CommandBlock`), `DispenserBlock.tick` → `dispenseFrom`
        // (`DispenserBlock:…`) and `CrafterBlock.tick` → `dispenseFrom` (`CrafterBlock`)
        // need the server's entities, the recipe table and item spawns when there is a command, an item
        // or a matching recipe. With `inline_empty_hosts` the empty ones run here, in drain order;
        // everything else goes to the host. The bell's resonation/heard-bell ticks likewise need the
        // entity store, so they return to the host on the live drain (the offline drain has no
        // entities to glow or notify, so its bell tick is the empty case).
        if crate::command_block::is_command_block_name(block.name())
            || matches!(block.name(), "minecraft:dispenser" | "minecraft:dropper" | "minecraft:crafter" | "minecraft:bell")
        {
            if server.get_block(pos).block() == block {
                let state = server.get_block(pos);
                let handled = inline_empty_hosts
                    && if crate::command_block::is_command_block_name(block.name()) {
                        crate::command_block::tick_without_command(server, pos)
                    } else if block.name() == "minecraft:crafter" {
                        crate::blocks::redstone::crafter_tick_empty(server, pos)
                    } else if block.name() == "minecraft:bell" {
                        true
                    } else {
                        crate::blocks::redstone::dispenser_tick_empty(server, pos, state)
                    };
                if !handled {
                    host_ticks.push(pos);
                }
            }
            continue;
        }
        tick_block(server, pos, block);
    }
}

#[inline(never)]
fn drain_fluid_ticks(mut server: &mut dyn LevelAccess) {
    #[cfg(feature = "fleet-profile")]
    let _drain_guard =
        crate::tick_profile::Guard::new(crate::tick_profile::Phase::FluidDrain);
    let server = &mut server;
    while let Some(run) = server.world_ticks_mut().fluids.to_run.pop_front() {
        let (pos, fluid) = (run.pos, run.key);
        server.scheduled_tick_runs(pos, RunKey::Fluid(fluid), run.trigger, run.priority);
        crate::probe::set_pos(pos);
        tick_fluid(server, pos, fluid);
    }
}

/// `ServerLevel.tick` `chunkSource.tick` → `forEachBlockTickingChunk` →
/// `tickChunk` (`ServerChunkCache`, `ChunkMap`,
/// `ServerLevel`). Registered only with `random_ticks` —
/// skipping the whole section (not just the block work) is what keeps the
/// `Level.random`/`randValue` streams untouched.
///
/// Despite the name, `ChunkMap.forEachBlockTickingChunk` walks
/// `DistanceManager.forEachEntityTickingChunk`
/// (`DistanceManager`) and skips holders with no ticking chunk,
/// so the domain is the **entity-ticking** chunks that are resident at
/// `Full` — one square of `simulation_distance` per player, not the wider
/// block-ticking one. Order is `ChunkPos` (`(x, z)`, the tracker's insertion
/// order for a single ticket), which is what the seeded `randValue` stream
/// depends on.
#[inline(always)]
pub fn tick_level_random(server: &mut impl LevelAccess) {
    tick_level_random_dyn(server)
}

/// Non-generic core of [`tick_level_random`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn tick_level_random_dyn(mut server: &mut dyn LevelAccess) {
    let server = &mut server;
    // Same ticket pass as the scheduled half (`ServerChunkCache
    // .tickChunks`) — idempotent: a second call in the same tick only runs the
    // snapshot's fingerprint check.
    server.refresh_tickets();
    if server.world().tickets().entity_ticking().is_empty() {
        let w = server.world_mut();
        w.random_tick_chunks.clear();
        w.random_tick_chunks_dirty = false;
        return;
    }
    let tick_speed = server.gamerule_int(crate::gamerules::rules::RANDOM_TICK_SPEED) as i32;
    let rt_bits = random_ticking_bits();
    {
        // (tick_speed <= 0 skips both loops in vanilla `tickChunk`.)
        //
        // Reuse the cached resident entity-ticking chunk list when neither
        // tickets nor chunk residency/halo status changed.
        let mut chunks = std::mem::take(&mut server.world_mut().random_tick_chunks);
        if server.world().random_tick_chunks_dirty {
            chunks.clear();
            {
                let world = server.world();
                for &cp in world.tickets().entity_ticking() {
                    if world.is_ticking(cp) {
                        chunks.push(cp);
                    }
                }
            }
            if !chunks.is_sorted() {
                chunks.sort();
            }
            server.world_mut().random_tick_chunks_dirty = false;
        }
        if tick_speed > 0 {
            #[cfg(feature = "fleet-profile")]
            RANDOM_TICK_CHUNKS.fetch_add(chunks.len() as u64, std::sync::atomic::Ordering::Relaxed);
        }
        for &cp in &chunks {
            tick_chunk_with_bits(*server, cp, tick_speed, rt_bits);
        }
        let world = server.world_mut();
        world.random_tick_chunks = chunks;
    }
}

#[cfg(feature = "fleet-profile")]
static RANDOM_TICK_CHUNKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "fleet-profile")]
static RT_PRECIP_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "fleet-profile")]
static RT_SCAN_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "fleet-profile")]
static RT_JOIN_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "fleet-profile")]
static RT_HITS_TOTAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Drain opt-in `fleet-profile` cumulative random-ticked chunk count.
#[cfg(feature = "fleet-profile")]
pub fn take_random_tick_chunks() -> u64 {
    RANDOM_TICK_CHUNKS.swap(0, std::sync::atomic::Ordering::Relaxed)
}

/// Drain opt-in `fleet-profile` random-tick sub-stage timings:
/// `(precip_ns, scan_ns, join_ns, hits_total)`.
#[cfg(feature = "fleet-profile")]
pub fn take_random_tick_profile() -> (u64, u64, u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    (
        RT_PRECIP_NS.swap(0, Relaxed),
        RT_SCAN_NS.swap(0, Relaxed),
        RT_JOIN_NS.swap(0, Relaxed),
        RT_HITS_TOTAL.swap(0, Relaxed),
    )
}

/// Reusable per-worker hit buffer for [`tick_level_random_parallel_with_scratch`].
pub trait RandomHitsScratch: Send {
    fn random_hits_mut(&mut self) -> &mut Vec<(BlockPos, BlockState)>;
}

impl RandomHitsScratch for Vec<(BlockPos, BlockState)> {
    #[inline]
    fn random_hits_mut(&mut self) -> &mut Vec<(BlockPos, BlockState)> {
        self
    }
}

/// Parallel Tier 2 random-tick pass using default partition scratch vectors.
/// Prefer [`tick_level_random_parallel_with_scratch`] on hot server ticks to
/// reuse persistent worker scratch buffers without per-tick allocation.
pub fn tick_level_random_parallel(server: &mut impl LevelAccess, pool: &crate::fork_join::ForkJoinPool) {
    let partitions = pool.num_threads().max(1);
    tick_level_random_parallel_with_scratch(server, pool, partitions, Vec::new);
}

/// Tier 2 parallel random-tick pass over `&World` with persistent per-worker
/// scratch reuse and L1 `rt_bits` block-state filtering.
///
/// Falls back to bit-exact serial [`tick_chunk_with_bits`] when fewer than 64
/// entity-ticking chunks are active. Above 64 chunks:
/// 1. Runs precipitation pre-rolls serially (zero-alloc borrow dance matching
///    vanilla's `nextInt(48)` stream).
/// 2. Splits sorted `chunks` into contiguous partitions (`<= partitions`) and
///    samples randomly-ticking sections in parallel across `pool`, writing hits
///    into each partition's checked-out [`RandomHitsScratch`] using the compact
///    L1 `rt_bits` bitset + `section.get_block_index`. Each chunk's RNG seed is
///    derived from `(base_rand, global_chunk_idx)`, making results independent
///    of worker thread count.
/// 3. Joins serially in exact partition / chunk / section order, re-verifying
///    the live block state before dispatching block/fluid random ticks.
pub fn tick_level_random_parallel_with_scratch<S, F>(
    server: &mut impl LevelAccess,
    pool: &crate::fork_join::ForkJoinPool,
    partitions: usize,
    checkout: F,
) where
    S: RandomHitsScratch,
    F: Fn() -> S + Sync,
{

    server.refresh_tickets();
    if server.world().tickets().entity_ticking().is_empty() {
        let w = server.world_mut();
        w.random_tick_chunks.clear();
        w.random_tick_chunks_dirty = false;
        return;
    }
    let tick_speed = server.gamerule_int(crate::gamerules::rules::RANDOM_TICK_SPEED) as i32;
    let rt_bits = random_ticking_bits();
    let mut chunks = std::mem::take(&mut server.world_mut().random_tick_chunks);
    if server.world().random_tick_chunks_dirty {
        chunks.clear();
        {
            let world = server.world();
            for &cp in world.tickets().entity_ticking() {
                if world.is_ticking(cp) {
                    chunks.push(cp);
                }
            }
        }
        if !chunks.is_sorted() {
            chunks.sort_unstable();
        }
        server.world_mut().random_tick_chunks_dirty = false;
    }

    if tick_speed <= 0 {
        server.world_mut().random_tick_chunks = chunks;
        return;
    }
    #[cfg(feature = "fleet-profile")]
    RANDOM_TICK_CHUNKS.fetch_add(chunks.len() as u64, std::sync::atomic::Ordering::Relaxed);

    // Work-scaled serial fallback: below 4096 chunk-samples (~1365 chunks at
    // default randomTickSpeed=3), serial execution beats fork-join dispatch
    // overhead and avoids worker wakeups on small/medium worlds.
    if chunks.len().saturating_mul(tick_speed as usize) < 4096 {
        for &cp in &chunks {
            tick_chunk_with_bits(server, cp, tick_speed, rt_bits);
        }
        server.world_mut().random_tick_chunks = chunks;
        return;
    }

    // 1) Serial precipitation RNG roll (pure integer LCG + `nextInt(48)`, ~0.05 ms).
    //    Read-only eligibility (`should_freeze` / `should_snow` / cauldron) is evaluated
    //    in parallel inside the ForkJoinPool tile pass using the already-resolved `&LoadedChunk`,
    //    so only the ~0–5 mutating columns touch the tick thread.
    #[cfg(feature = "fleet-profile")]
    let rt_t0 = std::time::Instant::now();
    let raining = server.world().weather.raining;
    let sea_level = server.dimension_spec().sea_level;
    let min_y = server.min_y();
    let max_y = server.max_y();
    let water_evaporates = server.dimension_spec().water_evaporates;
    let max_snow_height = if raining {
        server.gamerule_int(crate::gamerules::rules::MAX_SNOW_ACCUMULATION_HEIGHT) as i32
    } else {
        0
    };
    let fire_spread_radius =
        server.gamerule_int(crate::gamerules::rules::FIRE_SPREAD_RADIUS_AROUND_PLAYER);
    let mut player_xyz: Vec<[f64; 3]> = Vec::new();
    let mut min_py = f64::INFINITY;
    let mut max_py = f64::NEG_INFINITY;
    if fire_spread_radius > 0 {
        server.any_player(&mut |p| {
            if !p.spectator {
                player_xyz.push([p.pos.x, p.pos.y, p.pos.z]);
                min_py = min_py.min(p.pos.y);
                max_py = max_py.max(p.pos.y);
            }
            false
        });
    }
    let player_xyz_slice = player_xyz.as_slice();
    let mut precip_rolls: Vec<(usize, BlockPos)> =
        Vec::with_capacity((chunks.len() * tick_speed as usize) / 40 + 16);
    {
        let wt = server.world_ticks_mut();
        for (chunk_idx, &cp) in chunks.iter().enumerate() {
            let min_x = cp.x << 4;
            let min_z = cp.z << 4;
            for _ in 0..tick_speed {
                if wt.random.next_int_bound(48) == 0 {
                    precip_rolls.push((chunk_idx, wt.block_random_pos(min_x, 0, min_z, 15)));
                }
            }
        }
    }

    // 2) Parallel read-only section sampling + precipitation filter over `&World`
    //    using L1 `rt_bits`, tile pipelining with software prefetch, and provable
    //    no-op hit elimination (pointed_dripstone, lava, leaves, dark/dirtless grass).
    #[cfg(feature = "fleet-profile")]
    let rt_t1 = {
        let now = std::time::Instant::now();
        RT_PRECIP_NS.fetch_add(now.duration_since(rt_t0).as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        now
    };
    let tables = rt_filter_tables();
    let ignited_bits = ignited_by_lava_bits();
    let sky_darken = crate::access::ShapeContext::sky_darken(server);
    let base_rand = server.world_ticks().rand_value;
    let _ = partitions;
    const TILE_CHUNKS: usize = 64;
    let actual_parts = chunks.len().div_ceil(TILE_CHUNKS);
    let num_workers = pool.num_threads().max(1);
    let worker_scratches: Vec<std::sync::Mutex<Option<S>>> =
        (0..num_workers).map(|_| std::sync::Mutex::new(None)).collect();
    let worker_spans: Vec<std::sync::Mutex<Vec<(usize, usize, usize)>>> =
        (0..num_workers).map(|_| std::sync::Mutex::new(Vec::new())).collect();
    let worker_precip: Vec<std::sync::Mutex<Vec<(usize, BlockPos)>>> =
        (0..num_workers).map(|_| std::sync::Mutex::new(Vec::new())).collect();

    {
        struct WorkerState<'a, S: RandomHitsScratch> {
            worker_id: usize,
            scratch: Option<S>,
            spans: Vec<(usize, usize, usize)>,
            precip_hits: Vec<(usize, BlockPos)>,
            tile_secs: Vec<(&'a crate::state::LoadedChunk, usize, i32, i32, i32, &'a mc_world::section::Section, i32)>,
            scratches_out: &'a [std::sync::Mutex<Option<S>>],
            spans_out: &'a [std::sync::Mutex<Vec<(usize, usize, usize)>>],
            precip_out: &'a [std::sync::Mutex<Vec<(usize, BlockPos)>>],
        }
        impl<S: RandomHitsScratch> Drop for WorkerState<'_, S> {
            fn drop(&mut self) {
                if let Some(s) = self.scratch.take() {
                    *self.scratches_out[self.worker_id]
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(s);
                }
                if !self.spans.is_empty() {
                    *self.spans_out[self.worker_id]
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = std::mem::take(&mut self.spans);
                }
                if !self.precip_hits.is_empty() {
                    *self.precip_out[self.worker_id]
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = std::mem::take(&mut self.precip_hits);
                }
            }
        }

        let world = server.world();
        let has_sky_light = world.has_sky_light();
        let precip_slice = precip_rolls.as_slice();
        pool.for_each_index_with_init(
            actual_parts,
            |worker_id| {
                let mut scratch = checkout();
                scratch.random_hits_mut().clear();
                WorkerState {
                    worker_id,
                    scratch: Some(scratch),
                    spans: Vec::new(),
                    precip_hits: Vec::new(),
                    tile_secs: Vec::with_capacity(TILE_CHUNKS * 8),
                    scratches_out: &worker_scratches,
                    spans_out: &worker_spans,
                    precip_out: &worker_precip,
                }
            },
            |state, part_idx| {
                let start = part_idx * TILE_CHUNKS;
                let end = (start + TILE_CHUNKS).min(chunks.len());
                let batch = &chunks[start..end];
                let hits = state.scratch.as_mut().expect("active worker scratch").random_hits_mut();
                let hit_start = hits.len();
                let base_chunk_idx = start;

                // Resolve all `&LoadedChunk`s in the 64-chunk tile upfront and prefetch
                // each chunk's `sections` slice to overlap DRAM hash-lookup latency.
                let mut resolved: [std::mem::MaybeUninit<(usize, ChunkPos, &crate::state::LoadedChunk)>; TILE_CHUNKS] =
                    [const { std::mem::MaybeUninit::uninit() }; TILE_CHUNKS];
                let mut resolved_len = 0usize;
                let mut p_cursor = precip_slice.partition_point(|&(ci, _)| ci < start);

                for (local_idx, &cp) in batch.iter().enumerate() {
                    let Some(lc) = world.chunk(cp) else {
                        continue;
                    };
                    let global_idx = base_chunk_idx + local_idx;
                    while p_cursor < precip_slice.len() && precip_slice[p_cursor].0 < global_idx {
                        p_cursor += 1;
                    }
                    while p_cursor < precip_slice.len() && precip_slice[p_cursor].0 == global_idx {
                        let ppos = precip_slice[p_cursor].1;
                        if precip_may_mutate(
                            world, lc, ppos, raining, max_snow_height, sea_level, min_y, max_y, tables,
                        ) {
                            state.precip_hits.push((p_cursor, ppos));
                        }
                        p_cursor += 1;
                    }
                    if lc.chunk.sections.len() <= 32 && lc.chunk.random_tick_section_mask == 0 {
                        continue;
                    }
                    #[cfg(target_arch = "x86_64")]
                    unsafe {
                        use std::arch::x86_64::{_mm_prefetch, _MM_HINT_T0};
                        _mm_prefetch(lc.chunk.sections.as_ptr() as *const i8, _MM_HINT_T0);
                    }
                    resolved[resolved_len].write((global_idx, cp, lc));
                    resolved_len += 1;
                }

                // Collect active randomly-ticking sections for this tile, precomputing
                // each section's exact `rand_value` start and prefetching `&Section` headers.
                state.tile_secs.clear();
                for slot in &resolved[..resolved_len] {
                    // SAFETY: `resolved[0..resolved_len]` were initialized above.
                    let &(global_idx, cp, lc) = unsafe { slot.assume_init_ref() };
                    let min_x = cp.x << 4;
                    let min_z = cp.z << 4;
                    let min_section = lc.chunk.range.min_section();
                    let mut rand_value = base_rand.wrapping_add(
                        (global_idx as i32).wrapping_mul(0x9E37_79B9u32 as i32),
                    );
                    if lc.chunk.sections.len() <= 32 {
                        let mut mask = lc.chunk.random_tick_section_mask;
                        while mask != 0 {
                            let i = mask.trailing_zeros() as usize;
                            mask &= mask - 1;
                            let Some(section) = lc.chunk.sections[i].as_deref() else {
                                continue;
                            };
                            let min_y_sec = (min_section + i as i32) << 4;
                            state.tile_secs.push((lc, i, min_x, min_z, min_y_sec, section, rand_value));
                            for _ in 0..tick_speed {
                                rand_value = rand_value.wrapping_mul(3).wrapping_add(1013904223);
                            }
                        }
                    } else {
                        for (i, sec_opt) in lc.chunk.sections.iter().enumerate() {
                            let Some(section) = sec_opt.as_deref() else {
                                continue;
                            };
                            if !section.is_randomly_ticking() {
                                continue;
                            }
                            let min_y_sec = (min_section + i as i32) << 4;
                            state.tile_secs.push((lc, i, min_x, min_z, min_y_sec, section, rand_value));
                            for _ in 0..tick_speed {
                                rand_value = rand_value.wrapping_mul(3).wrapping_add(1013904223);
                            }
                        }
                    }
                }

                let secs = state.tile_secs.as_slice();
                let secs_len = secs.len();
                #[cfg(target_arch = "x86_64")]
                {
                    let pre = secs_len.min(8);
                    for j in 0..pre {
                        let ptr = secs[j].5 as *const mc_world::section::Section as *const i8;
                        unsafe {
                            use std::arch::x86_64::{_mm_prefetch, _MM_HINT_T0};
                            _mm_prefetch(ptr, _MM_HINT_T0);
                            _mm_prefetch(ptr.add(64), _MM_HINT_T0);
                        }
                    }
                }

                for j in 0..secs_len {
                    #[cfg(target_arch = "x86_64")]
                    if j + 8 < secs_len {
                        let ptr = secs[j + 8].5 as *const mc_world::section::Section as *const i8;
                        unsafe {
                            use std::arch::x86_64::{_mm_prefetch, _MM_HINT_T0};
                            _mm_prefetch(ptr, _MM_HINT_T0);
                            _mm_prefetch(ptr.add(64), _MM_HINT_T0);
                        }
                    }
                    let (lc, sec_idx, min_x, min_z, min_y_sec, section, mut rand_value) = secs[j];
                    // Fast O(1) skip for lava-only sections strictly outside fire-spread range
                    // (zero extra cache lines — `ticking_block_count` is inline in `Section`).
                    if section.ticking_block_count == 0
                        && (fire_spread_radius == 0
                            || (fire_spread_radius > 0
                                && (player_xyz_slice.is_empty()
                                    || ((min_y_sec + 15) as f64) < min_py - fire_spread_radius as f64
                                    || (min_y_sec as f64) > max_py + fire_spread_radius as f64)))
                    {
                        continue;
                    }
                    if tick_speed == 3 {
                        let r1 = rand_value.wrapping_mul(3).wrapping_add(1013904223);
                        let r2 = r1.wrapping_mul(3).wrapping_add(1013904223);
                        let r3 = r2.wrapping_mul(3).wrapping_add(1013904223);
                        for r in [r1, r2, r3] {
                            let val = r >> 2;
                            let lx = (val & 15) as usize;
                            let ly = ((val >> 16) & 15) as usize;
                            let lz = ((val >> 8) & 15) as usize;
                            if let Some(state_hit) =
                                section.random_tick_state_at(((ly << 4) | lz) << 4 | lx, rt_bits)
                            {
                                filter_and_push_rt_hit(
                                    world, lc, sec_idx, section, min_x, min_y_sec, min_z,
                                    lx, ly, lz, state_hit, tables, ignited_bits, has_sky_light,
                                    sky_darken, water_evaporates, fire_spread_radius,
                                    player_xyz_slice, min_py, max_py, hits,
                                );
                            }
                        }
                    } else {
                        for _ in 0..tick_speed {
                            rand_value = rand_value.wrapping_mul(3).wrapping_add(1013904223);
                            let val = rand_value >> 2;
                            let lx = (val & 15) as usize;
                            let ly = ((val >> 16) & 15) as usize;
                            let lz = ((val >> 8) & 15) as usize;
                            if let Some(state_hit) =
                                section.random_tick_state_at(((ly << 4) | lz) << 4 | lx, rt_bits)
                            {
                                filter_and_push_rt_hit(
                                    world, lc, sec_idx, section, min_x, min_y_sec, min_z,
                                    lx, ly, lz, state_hit, tables, ignited_bits, has_sky_light,
                                    sky_darken, water_evaporates, fire_spread_radius,
                                    player_xyz_slice, min_py, max_py, hits,
                                );
                            }
                        }
                    }
                }
                let hit_end = hits.len();
                if hit_end > hit_start {
                    state.spans.push((part_idx, hit_start, hit_end));
                }
            },
        );
    }

    // Deterministically advance the level's LCG for the next tick.
    {
        let mut rv = base_rand;
        for _ in 0..chunks.len().min(32) {
            rv = rv.wrapping_mul(3).wrapping_add(1013904223);
        }
        server.world_ticks_mut().rand_value = rv;
    }

    // 3) Serial join: first dispatch surviving precipitation hits in exact roll order,
    //    then dispatch surviving random-tick hits in exact tile / chunk / section order.
    #[cfg(feature = "fleet-profile")]
    let rt_t2 = {
        let now = std::time::Instant::now();
        RT_SCAN_NS.fetch_add(now.duration_since(rt_t1).as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        now
    };
    {
        let mut all_precip: smallvec::SmallVec<[(usize, BlockPos); 16]> = smallvec::SmallVec::new();
        for pm in worker_precip {
            all_precip.extend(pm.into_inner().unwrap_or_else(|e| e.into_inner()));
        }
        if !all_precip.is_empty() {
            all_precip.sort_unstable_by_key(|&(ord, _)| ord);
            for (_, ppos) in all_precip {
                crate::weather::tick_precipitation(server, raining, ppos);
            }
        }
    }
    #[cfg(feature = "fleet-profile")]
    let mut rt_hits_count = 0u64;
    let mut scratches: smallvec::SmallVec<[Option<S>; 8]> = worker_scratches
        .into_iter()
        .map(|m| m.into_inner().unwrap_or_else(|e| e.into_inner()))
        .collect();
    let mut tile_locs: smallvec::SmallVec<[(usize, usize, usize); 32]> =
        smallvec::smallvec![(usize::MAX, 0, 0); actual_parts];
    for (wid, spans_m) in worker_spans.into_iter().enumerate() {
        let spans = spans_m.into_inner().unwrap_or_else(|e| e.into_inner());
        for (part_idx, hit_start, hit_end) in spans {
            tile_locs[part_idx] = (wid, hit_start, hit_end);
        }
    }
    for (wid, hit_start, hit_end) in tile_locs {
        if wid == usize::MAX {
            continue;
        }
        let hits = scratches[wid].as_mut().expect("worker scratch present").random_hits_mut();
        for idx in hit_start..hit_end {
            #[cfg(feature = "fleet-profile")]
            {
                rt_hits_count += 1;
            }
            let (pos, state) = hits[idx];
            crate::probe::set_pos(pos);
            let live = server.world().block_state(pos);
            if live != state {
                continue;
            }
            let phys = state.physics();
            if phys.randomly_ticking {
                dispatch_block_random_tick(server, pos, state);
            }
            if phys.fluid_randomly_ticking {
                if let Some(kind) = crate::fluid::FluidKind::from_id(phys.fluid_type) {
                    crate::fluid::random_tick(server, pos, kind);
                }
            }
        }
    }
    drop(scratches);
    #[cfg(feature = "fleet-profile")]
    {
        RT_JOIN_NS.fetch_add(rt_t2.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        RT_HITS_TOTAL.fetch_add(rt_hits_count, std::sync::atomic::Ordering::Relaxed);
    }

    server.world_mut().random_tick_chunks = chunks;
}

/// `ServerLevel.tickBlock` — only run when the scheduled block still
/// matches the world (`state.is(type)`).
fn tick_block(server: &mut impl LevelAccess, pos: BlockPos, block: Block) {
    let state = server.get_block(pos);
    if state.block() != block {
        return;
    }
    dispatch_block_tick(server, pos, state);
}

/// `ServerLevel.tickFluid` — `fluidState.is(type)`.
fn tick_fluid(server: &mut impl LevelAccess, pos: BlockPos, fluid: crate::fluid::FluidKind) {
    let state = server.get_block(pos);
    let phys = state.physics();
    if !phys.has_fluid || phys.fluid_type != fluid.id() {
        return;
    }
    crate::fluid::tick(server, pos, state, fluid);
}

/// Block-tick dispatch (`BlockBehaviour.tick`) through the profile's
/// `BlockBehaviors` table: liquids + fire keep their sibling-module
/// routing, everything else goes through `world::behavior::tick` (W3).
/// Kinds whose feature is off were collapsed to `Plain` at boot, so a
/// queued tick on a now-`Plain` block is a no-op.
fn dispatch_block_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    match server.behaviors().kind(state.block()) {
        crate::blocks::Kind::Liquid => crate::fluid::liquid_block_tick(server, pos, state),
        crate::blocks::Kind::Fire => crate::fire::tick(server, pos, state),
        _ => crate::behavior::tick(server, pos, state),
    }
}


/// `ServerLevel.tickChunk` (26.3, ServerLevel): precipitation
/// first, then `randomTickSpeed` draws only for randomly-ticking sections.
#[cfg(test)]
#[inline(always)]
fn tick_chunk(server: &mut impl LevelAccess, cp: ChunkPos, tick_speed: i32) {
    tick_chunk_with_bits(server, cp, tick_speed, random_ticking_bits());
}

#[inline(never)]
fn tick_chunk_with_bits(mut server: &mut dyn LevelAccess, cp: ChunkPos, tick_speed: i32, rt_bits: &[u64]) {
    let server = &mut server;
    if tick_speed <= 0 {
        return;
    }

    let min_x = cp.x << 4;
    let min_z = cp.z << 4;

    // `iceandsnow` loop (`ServerLevel`): one `nextInt(48)` per
    // tickSpeed unit on `Level.random`, and a `getBlockRandomPos` for each hit.
    // `tickPrecipitation` itself draws nothing, so the stream stays bit-exact.
    let raining = server.world().weather.raining;
    let mut precip_left = tick_speed;
    while precip_left > 0 {
        let hit = {
            let wt = server.world_ticks_mut();
            let mut hit = None;
            while precip_left > 0 {
                precip_left -= 1;
                if wt.random.next_int_bound(48) == 0 {
                    hit = Some(wt.block_random_pos(min_x, 0, min_z, 15));
                    break;
                }
            }
            hit
        };
        let Some(pos) = hit else { break };
        crate::weather::tick_precipitation(server, raining, pos);
    }

    // Hold a single `&LoadedChunk` borrow and local `rand_value` across all
    // inert sections and inert block picks; release only when a callback fires
    // (which may mutate `server`, `rand_value`, or chunk sections).
    let mut i = 0;
    let mut section_count = usize::MAX;
    let mut min_section = 0;
    let mut active_remaining = 0;
    let mut rand_value = server.world_ticks().rand_value;
    let mut rand_dirty = false;

    while i < section_count {
        let hit = {
            let Some(lc) = server.world().chunk(cp) else { break };
            if section_count == usize::MAX {
                min_section = lc.chunk.range.min_section();
                section_count = lc.chunk.sections.len();
            }
            let mut found = None;
            while i < section_count {
                // Check on entry, not in a snapshot of the whole chunk: an
                // earlier section's growth can make a later section start/stop
                // ticking. Once entered, vanilla still draws tick_speed times
                // even if a callback removes the last ticking block from this
                // section.
                if active_remaining == 0 {
                    if section_count <= 32 {
                        let rem_mask = lc.chunk.random_tick_section_mask & (!0u32 << i);
                        if rem_mask == 0 {
                            i = section_count;
                            break;
                        }
                        i = rem_mask.trailing_zeros() as usize;
                        if i >= section_count {
                            break;
                        }
                    } else if !lc.chunk.sections[i]
                        .as_ref()
                        .is_some_and(|section| section.is_randomly_ticking())
                    {
                        i += 1;
                        continue;
                    }
                    active_remaining = tick_speed;
                }
                let min_y = (min_section + i as i32) << 4;
                if let Some(section) = lc.chunk.sections[i].as_deref() {
                    while active_remaining > 0 {
                        active_remaining -= 1;
                        rand_value = rand_value.wrapping_mul(3).wrapping_add(1013904223);
                        rand_dirty = true;
                        let val = rand_value >> 2;
                        let lx = (val & 15) as usize;
                        let ly = ((val >> 16) & 15) as usize;
                        let lz = ((val >> 8) & 15) as usize;
                        if let Some(state) = section.random_tick_state_at(((ly << 4) | lz) << 4 | lx, rt_bits) {
                            let pos = BlockPos::new(
                                min_x.wrapping_add(lx as i32),
                                min_y.wrapping_add(ly as i32),
                                min_z.wrapping_add(lz as i32),
                            );
                            crate::probe::set_pos(pos);
                            found = Some((pos, state));
                            break;
                        }
                    }
                } else {
                    while active_remaining > 0 {
                        active_remaining -= 1;
                        rand_value = rand_value.wrapping_mul(3).wrapping_add(1013904223);
                        rand_dirty = true;
                    }
                }
                if found.is_some() {
                    break;
                }
                i += 1;
            }
            found
        };
        let Some((pos, state)) = hit else { break };
        if active_remaining == 0 {
            i += 1;
        }
        // Publish before dispatch, which can draw positions/randoms itself
        // or change this section's palette and counters.
        server.world_ticks_mut().rand_value = rand_value;
        rand_dirty = false;
        let phys = state.physics();
        if phys.randomly_ticking {
            dispatch_block_random_tick(server, pos, state);
        }
        // `FluidState fluidState = blockState.getFluidState()` —
        // ServerLevel reads the fluid from the SAME state
        // snapshot (one `getBlockState` per roll, both checks).
        if phys.fluid_randomly_ticking {
            if let Some(kind) = crate::fluid::FluidKind::from_id(phys.fluid_type) {
                crate::fluid::random_tick(server, pos, kind);
            }
        }
        rand_value = server.world_ticks().rand_value;
    }
    if rand_dirty {
        server.world_ticks_mut().rand_value = rand_value;
    }
}

/// `BlockState.randomTick` dispatch through `BlockBehaviors` — liquids
/// (delegating to the fluid state) are ours; fire has no randomTick;
/// others → `behavior::random_tick`.
fn dispatch_block_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    match server.behaviors().kind(state.block()) {
        crate::blocks::Kind::Liquid => {
            // `LiquidBlock.randomTick` → `fluidState.randomTick`.
            if let Some(kind) =
                crate::fluid::FluidKind::from_id(state.physics().fluid_type)
            {
                crate::fluid::random_tick(server, pos, kind);
            }
        }
        _ => crate::behavior::random_tick(server, pos, state),
    }
}

#[cfg(test)]
mod container_unload_tests {
    use super::*;

    /// A chunk that unloads takes its pending ticks out of the level: they neither run nor stay queued, the
    /// next chunk's ticks are untouched, and the saved list installs them again with the remaining delay.
    #[test]
    fn an_unloaded_chunk_takes_its_ticks_out_of_the_level() {
        let stone = Block::from_name("minecraft:stone").expect("stone");
        let mut ticks = WorldTicks::new();
        let here = ChunkPos::new(0, 0);
        let (a, b) = (BlockPos::new(3, 64, 3), BlockPos::new(83, 64, 83));
        ticks.schedule_block(a, stone, 40, 0, true);
        ticks.schedule_block(b, stone, 40, 0, true);
        ticks.set_game_time(ticks.game_time() + 10);
        let (saved, _) = ticks.saved_ticks_of(here);
        assert_eq!(saved.len(), 1, "the chunk saves its pending tick");
        assert_eq!(saved[0].delay, 30, "with the delay that remains");

        ticks.remove_chunk(here);
        assert!(!ticks.blocks.has_scheduled(a, stone), "the unloaded chunk's tick left the level");
        assert!(ticks.blocks.has_scheduled(b, stone), "the other chunk keeps its tick");
        // Far past the trigger: the removed tick is never collected.
        let now = ticks.game_time() + 1000;
        ticks.blocks.collect(now, usize::MAX, |_| true);
        assert_eq!(ticks.blocks.to_run.iter().map(|t| t.pos).collect::<Vec<_>>(), vec![b]);

        // The chunk loads again: its saved tick is back, 30 ticks from now.
        ticks.install_saved_ticks(&saved, &[]);
        assert!(ticks.blocks.has_scheduled(a, stone), "the reloaded chunk's tick is queued again");
        let (again, _) = ticks.saved_ticks_of(here);
        assert_eq!(again[0].delay, 30, "the remaining delay did not run down while the chunk was unloaded");
    }

    /// Runs the ticks of one chunk over game time 0..=60 and returns each run as (game time, position) in run order.
    /// `unload` = (time, gap): the chunk is saved and its containers removed at `time`, and installed again `gap`
    /// ticks later with the delays it saved, as `World::queue_save` and the level's unload and load do.
    fn run_chunk_ticks(unload: Option<(i64, i64)>) -> Vec<(i64, BlockPos)> {
        let stone = Block::from_name("minecraft:stone").expect("stone");
        let water = crate::fluid::FluidKind::WATER;
        let here = ChunkPos::new(0, 0);
        let mut ticks = WorldTicks::with_seed(7, 9);
        ticks.schedule_block(BlockPos::new(3, 64, 3), stone, 12, 1, true);
        ticks.schedule_block(BlockPos::new(4, 64, 3), stone, 12, -1, true);
        ticks.schedule_block(BlockPos::new(5, 64, 3), stone, 25, 0, true);
        ticks.schedule_fluid(BlockPos::new(6, 64, 3), water, 7, true);
        let mut saved = None;
        let mut ran = Vec::new();
        for now in 0..=60 {
            ticks.set_game_time(now);
            if let Some((at, gap)) = unload {
                if now == at {
                    saved = Some(ticks.saved_ticks_of(here));
                    ticks.remove_chunk(here);
                }
                if now == at + gap
                    && let Some((blocks, fluids)) = saved.take()
                {
                    ticks.install_saved_ticks(&blocks, &fluids);
                }
            }
            ticks.blocks.collect(now, usize::MAX, |_| true);
            ticks.fluids.collect(now, usize::MAX, |_| true);
            ran.extend(ticks.blocks.to_run.drain(..).map(|t| (now, t.pos)));
            ran.extend(ticks.fluids.to_run.drain(..).map(|t| (now, t.pos)));
        }
        ran
    }

    /// An unload that saves and reloads a chunk at the same game time runs the same ticks at the same times as no
    /// unload. A reload `gap` ticks later runs what was pending `gap` ticks later: the saved delays are the remaining
    /// delays, and a chunk's ticks do not run while it is unloaded. Ticks due at one time run in priority order.
    #[test]
    fn a_save_and_reload_runs_the_same_ticks_at_the_same_time() {
        let plain = run_chunk_ticks(None);
        assert_eq!(plain.len(), 4, "every scheduled tick runs once");
        // Unloads before, between and after the runs: the fluid runs at 7, the repeaters at 12, the last block at 25.
        for at in [0, 3, 7, 8, 12, 13, 25, 40, 59] {
            assert_eq!(run_chunk_ticks(Some((at, 0))), plain, "an unload and reload at {at} changes nothing");
            let shifted: Vec<(i64, BlockPos)> = plain.iter().map(|&(t, p)| (if t >= at { t + 3 } else { t }, p)).collect();
            assert_eq!(run_chunk_ticks(Some((at, 3))), shifted, "an unload at {at} and a reload 3 ticks later runs the pending ticks 3 ticks later");
        }
        let at_twelve: Vec<BlockPos> = plain.iter().filter(|(t, _)| *t == 12).map(|&(_, p)| p).collect();
        assert_eq!(at_twelve, vec![BlockPos::new(4, 64, 3), BlockPos::new(3, 64, 3)], "priority -1 runs before priority 1");
    }

    /// `LevelChunkTicks.pack` saves in sub-tick order, so reloading a chunk cannot reorder ticks that share a
    /// trigger and priority (`LevelChunkTicks`, `SUB_TICK_ORDERING` at `LevelChunkTicks`).
    #[test]
    fn a_save_and_reload_preserves_equal_tick_sub_order() {
        let stone = Block::from_name("minecraft:stone").expect("stone");
        let water = crate::fluid::FluidKind::WATER;
        let here = ChunkPos::new(0, 0);
        let blocks = [
            BlockPos::new(3, 64, 3),
            BlockPos::new(4, 64, 3),
            BlockPos::new(5, 64, 3),
            BlockPos::new(6, 64, 3),
            BlockPos::new(7, 64, 3),
            BlockPos::new(8, 64, 3),
            BlockPos::new(9, 64, 3),
        ];
        let fluids = [
            BlockPos::new(3, 64, 6),
            BlockPos::new(4, 64, 6),
            BlockPos::new(5, 64, 6),
            BlockPos::new(6, 64, 6),
            BlockPos::new(7, 64, 6),
            BlockPos::new(8, 64, 6),
            BlockPos::new(9, 64, 6),
        ];
        let early_block = BlockPos::new(10, 64, 3);
        let early_fluid = BlockPos::new(10, 64, 6);
        let mut ticks = WorldTicks::new();
        ticks.set_game_time(11);
        for &pos in &blocks {
            ticks.schedule_block(pos, stone, 40, 0, true);
        }
        for &pos in &fluids {
            ticks.schedule_fluid(pos, water, 40, true);
        }
        // These later-scheduled overdue ticks bubble to the root of their heaps, making the backing arrays differ
        // from sub-tick order. Vanilla still saves the equal-trigger/equal-priority siblings in scheduling order.
        ticks.schedule_block(early_block, stone, -10, 0, true);
        ticks.schedule_fluid(early_fluid, water, -10, true);

        let mut want_saved_blocks = blocks.to_vec();
        want_saved_blocks.push(early_block);
        let mut want_saved_fluids = fluids.to_vec();
        want_saved_fluids.push(early_fluid);
        let mut want_run_blocks = vec![early_block];
        want_run_blocks.extend(blocks);
        let mut want_run_fluids = vec![early_fluid];
        want_run_fluids.extend(fluids);

        let (saved_blocks, saved_fluids) = ticks.saved_ticks_of(here);
        assert_eq!(
            saved_blocks.iter().map(|t| t.pos).collect::<Vec<_>>(),
            want_saved_blocks,
            "the chunk saves block ticks in their original sub-tick order"
        );
        assert_eq!(
            saved_fluids.iter().map(|t| t.pos).collect::<Vec<_>>(),
            want_saved_fluids,
            "the chunk saves fluid ticks in their original sub-tick order"
        );

        ticks.remove_chunk(here);
        ticks.install_saved_ticks(&saved_blocks, &saved_fluids);
        ticks.blocks.collect(51, usize::MAX, |_| true);
        ticks.fluids.collect(51, usize::MAX, |_| true);
        assert_eq!(
            ticks.blocks.to_run.iter().map(|t| t.pos).collect::<Vec<_>>(),
            want_run_blocks,
            "reloaded block ticks run in their original sub-tick order"
        );
        assert_eq!(
            ticks.fluids.to_run.iter().map(|t| t.pos).collect::<Vec<_>>(),
            want_run_fluids,
            "reloaded fluid ticks run in their original sub-tick order"
        );
    }

    #[test]
    fn pending_tick_extensions_survive_delay_changes_but_not_rescheduling() {
        let stone = Block::from_name("minecraft:stone").unwrap();
        let mut ticks = WorldTicks::with_seed(7, 9);
        let cp = ChunkPos::new(0, 0);
        let pos = BlockPos::new(3, 64, 3);
        let mut tag = mc_nbt::Compound::new();
        tag.put_str("custom", "original");
        let tick = SavedTick {
            name: stone.name().to_owned(), pos, delay: 40, priority: 0,
            extra: Some(std::sync::Arc::new(tag)),
        };
        ticks.install_saved_ticks(std::slice::from_ref(&tick), &[]);
        ticks.set_game_time(10);
        let (mut saved, mut fluids) = ticks.saved_ticks_of(cp);
        assert_eq!(saved[0].delay, 30);
        assert_eq!(saved[0].extra, tick.extra);
        ticks.blocks.clear_area(pos, pos);
        ticks.schedule_block(pos, stone, 1, 0, true);
        ticks.saved_ticks_into(cp, &mut saved, &mut fluids);
        assert_eq!(saved[0].extra, None);
        ticks.blocks.clear_area(pos, pos);
        ticks.install_saved_ticks(&[tick], &[]);
        ticks.blocks.collect(50, 1, |_| true);
        ticks.schedule_block(pos, stone, 100, 0, true);
        let (saved, _) = ticks.saved_ticks_of(cp);
        assert_eq!(saved[0].delay, 100);
        assert_eq!(saved[0].extra, None);
    }

    /// A tick cancelled before the save (a `/fill` clearing its area) is not in the saved list: the save reads the
    /// queue as it stands, not a copy taken when the tick was scheduled.
    #[test]
    fn a_cancelled_tick_is_not_saved() {
        let stone = Block::from_name("minecraft:stone").expect("stone");
        let here = ChunkPos::new(0, 0);
        let (a, b) = (BlockPos::new(3, 64, 3), BlockPos::new(5, 64, 5));
        let mut ticks = WorldTicks::with_seed(7, 9);
        ticks.schedule_block(a, stone, 40, 0, true);
        ticks.schedule_block(b, stone, 40, 0, true);
        ticks.set_game_time(10);
        ticks.blocks.clear_area(a, a);
        let (saved, _) = ticks.saved_ticks_of(here);
        assert_eq!(saved.iter().map(|t| (t.pos, t.delay)).collect::<Vec<_>>(), vec![(b, 30)]);
    }

    /// `saved_ticks_into` (the save path) writes exactly what `saved_ticks_of` builds, across a delay change, a
    /// tick that runs and removes itself, a new tick, and a repeat with no change. The vectors keep their entries
    /// (and `String`s) between calls: a steady chunk is rewritten in place.
    #[test]
    fn saved_ticks_into_matches_saved_ticks_of() {
        let stone = Block::from_name("minecraft:stone").expect("stone");
        let mut ticks = WorldTicks::new();
        let here = ChunkPos::new(0, 0);
        let (a, b) = (BlockPos::new(3, 64, 3), BlockPos::new(5, 64, 5));
        ticks.schedule_block(a, stone, 40, 0, true);
        ticks.schedule_block(b, stone, 20, 1, true);
        let (mut blocks, mut fluids) = (Vec::new(), Vec::new());

        let check = |ticks: &WorldTicks, blocks: &mut Vec<SavedTick>, fluids: &mut Vec<SavedTick>| {
            let any = ticks.saved_ticks_into(here, blocks, fluids);
            let (want_b, want_f) = ticks.saved_ticks_of(here);
            assert_eq!(any, !want_b.is_empty() || !want_f.is_empty());
            let key = |t: &SavedTick| (t.name.clone(), t.pos, t.delay, t.priority);
            assert_eq!(blocks.iter().map(key).collect::<Vec<_>>(), want_b.iter().map(key).collect::<Vec<_>>());
            assert_eq!(fluids.iter().map(key).collect::<Vec<_>>(), want_f.iter().map(key).collect::<Vec<_>>());
        };

        check(&ticks, &mut blocks, &mut fluids);
        let delays = |v: &[SavedTick]| {
            let mut d: Vec<i32> = v.iter().map(|t| t.delay).collect();
            d.sort_unstable();
            d
        };
        assert_eq!(delays(&blocks), vec![20, 40]);
        ticks.set_game_time(ticks.game_time() + 10);
        check(&ticks, &mut blocks, &mut fluids);
        assert_eq!(delays(&blocks), vec![10, 30], "delays follow game time");
        ticks.schedule_block(BlockPos::new(7, 64, 7), stone, 3, 0, true);
        check(&ticks, &mut blocks, &mut fluids);
        check(&ticks, &mut blocks, &mut fluids);
    }

    /// Collection removes a tick from the dedup set as it is collected, and
    /// only that tick: a container left partly drained (here by the per-tick
    /// cap) keeps its remaining ticks scheduled (a repeat schedule of one is
    /// still a duplicate), while a container emptied by collection leaves
    /// the set empty, so its positions can be scheduled again.
    #[test]
    fn a_partially_drained_container_keeps_its_remaining_ticks_scheduled() {
        let stone = Block::from_name("minecraft:stone").expect("stone");
        let mut ticks = WorldTicks::with_seed(7, 9);
        let (a, b, c) = (BlockPos::new(3, 64, 3), BlockPos::new(4, 64, 3), BlockPos::new(5, 64, 3));
        ticks.schedule_block(a, stone, 0, 0, true);
        ticks.schedule_block(b, stone, 0, 1, true);
        ticks.schedule_block(c, stone, 10, 0, true);

        // Cap 1: only `a` is collected; `b` and `c` stay queued and scheduled.
        ticks.blocks.collect(0, 1, |_| true);
        assert_eq!(ticks.blocks.to_run.iter().map(|t| t.pos).collect::<Vec<_>>(), vec![a]);
        assert!(!ticks.blocks.has_scheduled(a, stone), "the collected tick leaves the dedup set");
        assert!(ticks.blocks.has_scheduled(b, stone), "the capped-out due tick stays scheduled");
        assert!(ticks.blocks.has_scheduled(c, stone), "the future tick stays scheduled");
        ticks.schedule_block(b, stone, 0, 0, true);
        assert_eq!(
            ticks.saved_ticks_of(ChunkPos::new(0, 0)).0.len(),
            2,
            "re-scheduling a still-queued tick is a duplicate"
        );

        // Both remaining ticks collect at their trigger: the queue empties and
        // the dedup set with it, so the same positions schedule again.
        ticks.blocks.to_run.clear();
        ticks.blocks.collect(10, usize::MAX, |_| true);
        assert_eq!(ticks.blocks.to_run.iter().map(|t| t.pos).collect::<Vec<_>>(), vec![b, c]);
        assert!(!ticks.blocks.has_scheduled(b, stone));
        assert!(!ticks.blocks.has_scheduled(c, stone));
        ticks.blocks.to_run.clear();
        ticks.schedule_block(a, stone, 0, 0, true);
        ticks.schedule_block(b, stone, 0, 0, true);
        assert!(ticks.blocks.has_scheduled(a, stone), "a drained position schedules again");
        assert!(ticks.blocks.has_scheduled(b, stone), "a drained position schedules again");
        ticks.blocks.collect(10, usize::MAX, |_| true);
        assert_eq!(ticks.blocks.to_run.iter().map(|t| t.pos).collect::<Vec<_>>(), vec![a, b]);
    }
}

#[cfg(test)]
mod random_tick_schedule_tests {
    use super::*;
    use crate::offline::OfflineLevel;
    use mc_world::chunk::{Chunk, HeightRange};

    /// An offline level holding `resident` as `Full` chunks. `/forceload`ed
    /// chunks become `FORCED` tickets (`FORCED_TICKET_LEVEL` = 31), which is
    /// the only ticket source an offline host can carry — the host has no
    /// players, so `PLAYER_SIMULATION` never fires and the entity-ticking set
    /// is exactly the resident forced chunks.
    fn level_with(forced: &[ChunkPos], resident: &[ChunkPos], halo: &[ChunkPos]) -> OfflineLevel {
        let mut level = OfflineLevel::new(HeightRange::for_dimension("overworld"), "minecraft:overworld")
            .expect("offline level");
        for &cp in resident {
            level
                .world
                .insert_offline_chunk(Chunk::new(cp, HeightRange::OVERWORLD));
        }
        for &cp in forced {
            level.world.force_loaded.insert(cp);
        }
        for &cp in halo {
            level.world.mark_halo_for_test(cp);
        }
        level
    }

    /// The chunk list `tick_level_random` walks: `ChunkMap
    /// .forEachBlockTickingChunk` = `DistanceManager.forEachEntityTickingChunk`
    /// filtered to holders with a ticking chunk (`ChunkMap`), in
    /// `ChunkPos` order (`ChunkPos` implements `Comparable` on `(x, z)` and
    /// `DistanceManager` builds the tracker set in packed-long order, which is
    /// the same order for non-negative x; the port sorts explicitly because it
    /// keeps a vector, and the seeded `randValue`/`Level.random` consumption
    /// depends on the order).
    #[test]
    fn the_pass_walks_the_resident_entity_ticking_chunks_in_order() {
        let forced = [ChunkPos::new(2, -1), ChunkPos::new(-3, 4), ChunkPos::new(0, 0)];
        // (-3, 4) and (2, -1) are resident; (0, 0) is forced but not loaded,
        // so `forEachBlockTickingChunk`'s `getTickingChunk() != null` drops it.
        let resident = [ChunkPos::new(2, -1), ChunkPos::new(-3, 4)];
        let mut level = level_with(&forced, &resident, &[]);
        tick_level_random(&mut level);
        let mut want = resident.to_vec();
        want.sort();
        assert_eq!(
            level.world.random_tick_chunks, want,
            "the schedule is the resident entity-ticking set, deduplicated and sorted"
        );
    }

    /// The buffers are `clear`ed, not dropped: a second pass must produce the
    /// same list and must not inherit a single entry from the first, and the
    /// allocation must survive (that is the whole point of moving them onto
    /// the world).
    #[test]
    fn chunk_buffers_are_cleared_between_passes() {
        let forced = [ChunkPos::new(0, 0), ChunkPos::new(5, 3), ChunkPos::new(5, 3)];
        let resident = forced;
        let mut level = level_with(&forced, &resident, &[]);
        tick_level_random(&mut level);
        let first = level.world.random_tick_chunks.clone();
        assert_eq!(
            first,
            vec![ChunkPos::new(0, 0), ChunkPos::new(5, 3)],
            "two distinct chunks, the duplicate ticket does not duplicate the entry"
        );
        let cap = level.world.random_tick_chunks.capacity();
        // A second pass over the SAME inputs: the list must come out identical
        // (a leaked entry would show up as a duplicate or an extra chunk).
        tick_level_random(&mut level);
        assert_eq!(level.world.random_tick_chunks, first, "a reused buffer must not leak");
        assert!(level.world.random_tick_chunks.capacity() >= cap, "the buffer keeps its allocation");
        // And a pass over an EMPTY ticket set must end with an empty list, not
        // the previous one.
        level.world.force_loaded.clear();
        tick_level_random(&mut level);
        assert!(
            level.world.random_tick_chunks.is_empty(),
            "an empty ticket set leaves nothing behind: {:?}",
            level.world.random_tick_chunks
        );
    }

    /// A halo chunk is resident and `Full` but never ticks (`World::is_ticking`
    /// rejects it): the schedule must skip it even though its ticket says
    /// entity-ticking.
    #[test]
    fn halo_chunks_stay_out_of_the_schedule() {
        let at = ChunkPos::new(1, 1);
        let mut level = level_with(&[at], &[at], &[at]);
        tick_level_random(&mut level);
        assert!(
            level.world.random_tick_chunks.is_empty(),
            "a halo chunk never takes random ticks: {:?}",
            level.world.random_tick_chunks
        );
    }

    /// `Level.random` and `randValue` streams: `tickChunk` burns
    /// `random.nextInt(48)` per `tickSpeed` for the precipitation loop
    /// (`ServerLevel`) regardless of the section flags, then one
    /// `getBlockRandomPos` per randomly-ticking section per `tickSpeed`
    /// . An all-air chunk has no ticking section, so a pass must
    /// burn exactly `tickSpeed * #chunks` bounds draws and no more — the
    /// buffer reuse must not change the consumption.
    #[test]
    fn an_all_air_pass_burns_only_the_precipitation_rolls() {
        let forced = [ChunkPos::new(0, 0), ChunkPos::new(1, 0)];
        let mut level = level_with(&forced, &forced, &[]);
        let speed = level.gamerule_int(crate::gamerules::rules::RANDOM_TICK_SPEED) as i32;
        assert!(speed > 0, "the vanilla default randomTickSpeed is 3");
        // Seeded streams, so the two `Level.random`s start identical.
        *level.world_ticks_mut() = WorldTicks::with_seed(4242, 17);
        let mut reference = LegacyRandomSource::new(4242);
        for _ in 0..speed * 2 {
            let _ = reference.next_int_bound(48);
        }
        tick_level_random(&mut level);
        assert_eq!(
            level.world_ticks_mut().random.next_int_bound(48),
            reference.next_int_bound(48),
            "the pass consumed exactly the {} precipitation rolls the two chunks owe",
            speed * 2
        );
    }

    /// Straight translation of 26.3 ServerLevel. Deliberately
    /// use the general getter and publish every draw, unlike the fast walk.
    fn vanilla_tick_chunk(level: &mut OfflineLevel, cp: ChunkPos, speed: i32) {
        let (min_x, min_z) = (cp.x << 4, cp.z << 4);
        let raining = level.world.weather.raining;
        for _ in 0..speed {
            if level.world_ticks_mut().random.next_int_bound(48) == 0 {
                let pos = level.world_ticks_mut().block_random_pos(min_x, 0, min_z, 15);
                crate::weather::tick_precipitation(level, raining, pos);
            }
        }
        let range = level.world.chunk(cp).unwrap().chunk.range;
        for i in 0..range.section_count() {
            if !level.world.chunk(cp).unwrap().chunk.sections[i].as_ref()
                .is_some_and(|section| section.is_randomly_ticking())
            {
                continue;
            }
            let min_y = (range.min_section() + i as i32) << 4;
            for _ in 0..speed {
                let pos = level.world_ticks_mut().block_random_pos(min_x, min_y, min_z, 15);
                let state = level.get_block(pos);
                let phys = state.physics();
                if phys.randomly_ticking {
                    dispatch_block_random_tick(level, pos, state);
                }
                if phys.fluid_randomly_ticking {
                    if let Some(kind) = crate::fluid::FluidKind::from_id(phys.fluid_type) {
                        crate::fluid::random_tick(level, pos, kind);
                    }
                }
            }
        }
    }

    /// Mixed absent, inert, sparse, block-ticking and fluid-ticking sections,
    /// including callbacks that change palettes/counters and consume randoms.
    #[test]
    fn section_local_walk_matches_vanilla_draws_and_mutations() {
        let cp = ChunkPos::new(-2, 3);
        let mut fast = level_with(&[], &[cp], &[]);
        let mut reference = level_with(&[], &[cp], &[]);
        let ore = mc_data::block::state_from_name_and_props(
            "minecraft:redstone_ore", &[("lit", "true")],
        ).unwrap();
        let wart = Block::from_name("minecraft:nether_wart").unwrap().default_state();
        let stone = Block::from_name("minecraft:stone").unwrap().default_state();
        let lava = Block::from_name("minecraft:lava").unwrap().default_state();
        let soul_sand = Block::from_name("minecraft:soul_sand").unwrap().default_state();
        for level in [&mut fast, &mut reference] {
            let chunk = &mut level.world.chunk_mut(cp).unwrap().chunk;
            for y in [-64, 0, 31, 32, 64] {
                for z in 0..16 {
                    for x in 0..16 {
                        let state = match y {
                            -64 => stone,
                            0 => if (x + z) % 2 == 0 { ore } else { stone },
                            31 => soul_sand,
                            32 => wart,
                            _ => lava,
                        };
                        chunk.set_block(BlockPos::new((cp.x << 4) + x, y, (cp.z << 4) + z), state);
                    }
                }
            }
            *level.world_ticks_mut() = WorldTicks::with_seed(4242, 17);
        }
        for speed in [0, 3, 97, 3, 1024] {
            tick_chunk(&mut fast, cp, speed);
            vanilla_tick_chunk(&mut reference, cp, speed);
            assert_eq!(fast.world_ticks().rand_value, reference.world_ticks().rand_value);
            assert_eq!(
                fast.world_ticks_mut().random.next_int_bound(i32::MAX),
                reference.world_ticks_mut().random.next_int_bound(i32::MAX),
                "callbacks see exactly the same Level.random stream",
            );
            let a = &fast.world.chunk(cp).unwrap().chunk;
            let b = &reference.world.chunk(cp).unwrap().chunk;
            for y in -64..80 {
                for z in 0..16 {
                    for x in 0..16 {
                        let pos = BlockPos::new((cp.x << 4) + x, y, (cp.z << 4) + z);
                        assert_eq!(a.get_block(pos), b.get_block(pos), "state at {pos:?}");
                    }
                }
            }
        }
    }

    /// The section gate is not checked again after entry: even if its first
    /// random tick removes its only ticking block, the remaining draws run.
    #[test]
    fn emptied_section_still_consumes_its_remaining_draws() {
        let cp = ChunkPos::new(0, 0);
        let mut level = level_with(&[], &[cp], &[]);
        let mut expected = WorldTicks::with_seed(123, 17);
        let speed = 64;
        // Advance the precipitation prefix exactly, including its LCG hits.
        for _ in 0..speed {
            if expected.random.next_int_bound(48) == 0 {
                expected.block_random_pos(0, 0, 0, 15);
            }
        }
        let first = expected.block_random_pos(0, 64, 0, 15);
        let lit = mc_data::block::state_from_name_and_props(
            "minecraft:redstone_ore", &[("lit", "true")],
        ).unwrap();
        level.world.chunk_mut(cp).unwrap().chunk.set_block(first, lit);
        for _ in 1..speed {
            expected.block_random_pos(0, 64, 0, 15);
        }
        *level.world_ticks_mut() = WorldTicks::with_seed(123, 17);
        tick_chunk(&mut level, cp, speed);
        assert_eq!(level.get_block(first).property("lit"), Some("false"));
        assert_eq!(level.world_ticks().rand_value, expected.rand_value);
        let chunk = &level.world.chunk(cp).unwrap().chunk;
        assert!(!chunk.sections[chunk.section_index(64).unwrap()].as_ref().unwrap().is_randomly_ticking());
    }

    #[test]
    fn generated_sections_install_ticking_counts_before_first_tick() {
        use mc_worldgen::chunk::ProtoChunkSections;
        use mc_worldgen::feature::region::FeatureChunk;

        let cp = ChunkPos::new(0, 0);
        let mut proto = ProtoChunkSections::new(-64, 384, 0, 0);
        let grass = Block::from_name("minecraft:grass_block").unwrap().default_state();
        let lava = Block::from_name("minecraft:lava").unwrap().default_state();
        proto.set(1, 64, 2, grass);
        proto.set(3, 64, 4, lava);
        let mut chunk = crate::chunkgen::proto_to_chunk(cp, &FeatureChunk::new(proto));
        let i = chunk.section_index(64).unwrap();
        let section = chunk.sections[i].as_ref().unwrap();
        assert_eq!(section.ticking_block_count, grass.physics().randomly_ticking as u16
            + lava.physics().randomly_ticking as u16);
        assert_eq!(section.ticking_fluid_count, lava.physics().fluid_randomly_ticking as u16);
        assert!(section.is_randomly_ticking());
        chunk.set_block(BlockPos::new(1, 64, 2), BlockState::AIR);
        chunk.set_block(BlockPos::new(3, 64, 4), BlockState::AIR);
        assert!(!chunk.sections[i].as_ref().unwrap().is_randomly_ticking());
    }

    /// A callback in section 64..79 grows a cactus into section 80..95.
    /// Vanilla checks the latter only when it reaches it, not at chunk entry.
    #[test]
    fn growth_activates_a_later_section_in_the_same_chunk_pass() {
        let cp = ChunkPos::new(0, 0);
        let mut level = level_with(&[], &[cp], &[]);
        let speed = 3;
        // Y uses bits 18..21 of the cursor; vary those bits, not just the
        // low twelve bits (which cannot reach every section-local height).
        let (seed, first, mut expected) = (0..16).map(|bits| bits << 18).find_map(|seed| {
            let mut ticks = WorldTicks::with_seed(123, seed);
            for _ in 0..speed {
                if ticks.random.next_int_bound(48) == 0 {
                    ticks.block_random_pos(0, 0, 0, 15);
                }
            }
            let first = ticks.block_random_pos(0, 64, 0, 15);
            (first.y == 79).then_some((seed, first, ticks))
        }).expect("a position on the upper face");
        let cactus = mc_data::block::state_from_name_and_props(
            "minecraft:cactus", &[("age", "15")],
        ).unwrap();
        let sand = Block::from_name("minecraft:sand").unwrap().default_state();
        let chunk = &mut level.world.chunk_mut(cp).unwrap().chunk;
        chunk.set_block(BlockPos::new(first.x, first.y - 1, first.z), sand);
        chunk.set_block(first, cactus);
        for _ in 1..speed {
            expected.block_random_pos(0, 64, 0, 15);
        }
        for _ in 0..speed {
            expected.block_random_pos(0, 80, 0, 15);
        }
        *level.world_ticks_mut() = WorldTicks::with_seed(123, seed);
        tick_chunk(&mut level, cp, speed);
        assert_eq!(level.get_block(BlockPos::new(first.x, 80, first.z)).block().name(), "minecraft:cactus");
        assert_eq!(level.world_ticks().rand_value, expected.rand_value,
            "the newly ticking section consumes its own three draws");
    }

    /// Uniform (single-value palette) ticking section: after the first
    /// dispatch mutates the section (lit ore toggles to unlit, palette gains
    /// an entry), later draws must sample the new palette, not the old
    /// single value. Compared against the vanilla reference draw-by-draw,
    /// including the RNG streams.
    #[test]
    fn uniform_ticking_section_matches_vanilla_after_first_mutation() {
        use mc_world::container::{ContainerKind, PalettedContainer};
        use mc_world::section::Section;
        use std::sync::Arc;

        let cp = ChunkPos::new(0, 0);
        let lit = mc_data::block::state_from_name_and_props(
            "minecraft:redstone_ore", &[("lit", "true")],
        ).unwrap();
        let mut fast = level_with(&[], &[cp], &[]);
        let mut reference = level_with(&[], &[cp], &[]);
        for level in [&mut fast, &mut reference] {
            let surf = Chunk::new(cp, HeightRange::OVERWORLD)
                .section_index(64)
                .unwrap();
            let section = Arc::new(Section::from_yzx_slice_fused(
                &[lit.0; 4096],
                PalettedContainer::new(ContainerKind::Biomes, 0),
            ));
            assert!(section.states.single_value().is_some(), "fixture must be single-valued");
            assert!(section.is_randomly_ticking());
            level
                .world
                .chunk_mut(cp)
                .unwrap()
                .chunk
                .set_section(surf, Some(section));
            *level.world_ticks_mut() = WorldTicks::with_seed(4242, 17);
        }
        for speed in [3, 97] {
            tick_chunk(&mut fast, cp, speed);
            vanilla_tick_chunk(&mut reference, cp, speed);
            assert_eq!(fast.world_ticks().rand_value, reference.world_ticks().rand_value);
            assert_eq!(
                fast.world_ticks_mut().random.next_int_bound(i32::MAX),
                reference.world_ticks_mut().random.next_int_bound(i32::MAX),
            );
            let a = &fast.world.chunk(cp).unwrap().chunk;
            let b = &reference.world.chunk(cp).unwrap().chunk;
            for y in 48..96 {
                for z in 0..16 {
                    for x in 0..16 {
                        let pos = BlockPos::new(x, y, z);
                        assert_eq!(a.get_block(pos), b.get_block(pos), "state at {pos:?}");
                    }
                }
            }
        }
    }

    /// Wide palettes force the `rt_bits` fallback in
    /// `random_tick_state_at`: a section with > 64 distinct states (indirect
    /// palette, mask sentinel) and one with > 256 (global palette). Both
    /// must match the vanilla reference.
    #[test]
    fn wide_palette_sections_match_vanilla_via_rt_bits_fallback() {
        use mc_world::container::{ContainerKind, PalettedContainer};
        use mc_world::section::Section;
        use std::sync::Arc;

        // One representative state per distinct block, lit ore first so the
        // fixture actually dispatches.
        let lit = mc_data::block::state_from_name_and_props(
            "minecraft:redstone_ore", &[("lit", "true")],
        ).unwrap();
        let mut distinct: Vec<BlockState> = vec![lit];
        let mut seen: Vec<Block> = vec![lit.block()];
        for id in 0..mc_data::block::state_count() {
            let st = BlockState(id as u16);
            if !seen.contains(&st.block()) {
                seen.push(st.block());
                distinct.push(st);
                if distinct.len() >= 300 {
                    break;
                }
            }
        }
        assert!(distinct.len() >= 300, "state table must offer 300+ distinct blocks");

        let cp = ChunkPos::new(1, -1);
        let mut fast = level_with(&[], &[cp], &[]);
        let mut reference = level_with(&[], &[cp], &[]);
        for level in [&mut fast, &mut reference] {
            let surf = Chunk::new(cp, HeightRange::OVERWORLD)
                .section_index(64)
                .unwrap();
            let chunk = &mut level.world.chunk_mut(cp).unwrap().chunk;
            for (slot, n) in [(surf, 128usize), (surf + 1, 300usize)] {
                let mut v = [0u16; 4096];
                for (i, cell) in v.iter_mut().enumerate() {
                    *cell = distinct[i % n].0;
                }
                let section = Arc::new(Section::from_yzx_slice_fused(
                    &v,
                    PalettedContainer::new(ContainerKind::Biomes, 0),
                ));
                assert_eq!(
                    section.tickable_palette_mask,
                    u64::MAX,
                    "fixture must take the rt_bits fallback path"
                );
                assert!(section.is_randomly_ticking());
                chunk.set_section(slot, Some(section));
            }
            *level.world_ticks_mut() = WorldTicks::with_seed(777, 9);
        }
        for speed in [3, 64] {
            tick_chunk(&mut fast, cp, speed);
            vanilla_tick_chunk(&mut reference, cp, speed);
            assert_eq!(fast.world_ticks().rand_value, reference.world_ticks().rand_value);
            assert_eq!(
                fast.world_ticks_mut().random.next_int_bound(i32::MAX),
                reference.world_ticks_mut().random.next_int_bound(i32::MAX),
            );
            let a = &fast.world.chunk(cp).unwrap().chunk;
            let b = &reference.world.chunk(cp).unwrap().chunk;
            for y in 64..96 {
                for z in 0..16 {
                    for x in 0..16 {
                        let pos = BlockPos::new((cp.x << 4) + x, y, (cp.z << 4) + z);
                        assert_eq!(a.get_block(pos), b.get_block(pos), "state at {pos:?}");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod heightmap_exit_tests {
    use super::*;
    use crate::offline::OfflineLevel;
    use mc_world::chunk::{Chunk, HeightRange};

    fn level_with_chunk(cp: ChunkPos) -> OfflineLevel {
        let mut level = OfflineLevel::new(
            HeightRange::for_dimension("overworld"),
            "minecraft:overworld",
        )
        .expect("offline level");
        level
            .world
            .insert_offline_chunk(Chunk::new(cp, HeightRange::OVERWORLD));
        level
    }

    /// `World::top_solid` (`state.rs:1806-1830`) reads
    /// MOTION_BLOCKING_NO_LEAVES, not WORLD_SURFACE: on a tree column the two
    /// disagree, and the End→overworld exit
    /// (`default_respawn_transition`, `health.rs:1456-1466`) lands the
    /// traveller on the floor under the canopy rather than on top of it
    /// (`Heightmap.Types.MOTION_BLOCKING_NO_LEAVES` ignores leaves,
    /// `Heightmap`).
    #[test]
    fn top_solid_reads_the_no_leaves_heightmap_not_the_surface() {
        let cp = ChunkPos::new(0, 0);
        let mut level = level_with_chunk(cp);
        // A tree column: stone at y=63, oak leaves at y=66..=70.
        // WORLD_SURFACE counts the leaves (`Heightmap`), so its
        // first-available is 71; MOTION_BLOCKING_NO_LEAVES ignores them
        // (`Heightmap`), so its first-available stays at 64.
        let stone =
            mc_data::block::state_from_name_and_props("minecraft:stone", &[]).expect("stone");
        let leaves = mc_data::block::state_from_name_and_props(
            "minecraft:oak_leaves",
            &[("persistent", "true")],
        )
        .expect("oak_leaves");
        {
            let chunk = &mut level.world.chunk_mut(cp).expect("chunk").chunk;
            chunk.set_block(BlockPos::new(0, 63, 0), stone);
            for y in 66..=70 {
                chunk.set_block(BlockPos::new(0, y, 0), leaves);
            }
            chunk.prime_heightmaps();
        }
        assert_eq!(
            level.world.top_solid_opt(0, 0),
            Some(64),
            "top_solid must read MOTION_BLOCKING_NO_LEAVES (64), not WORLD_SURFACE (71)"
        );
        assert_eq!(level.world.top_solid(0, 0), 64);
    }
}

#[cfg(test)]
mod pending_tick_key_tests {
    use super::*;
    use crate::access::{LevelAccess, ShapeContext};
    use crate::offline::OfflineLevel;
    use mc_world::chunk::{Chunk, HeightRange};
    use std::cell::Cell;

    /// Vanilla resolves the saved list into `ticksPerPosition` once and uses
    /// that set for both reservation and lookup
    /// (`LevelChunkTicks`).
    /// Replaying N neighbor updates against N dormant ticks must be linear,
    /// not N reparses of every saved block name.
    #[test]
    fn dormant_tick_reservation_and_lookup_are_constant_time_per_key() {
        const N: usize = 4096;
        let cp = ChunkPos::new(0, 0);
        let mut chunk = Chunk::new(cp, HeightRange::OVERWORLD);
        let water = crate::fluid::FluidKind::WATER;
        let stone = Block::from_name("minecraft:stone").expect("stone");
        let mut positions = Vec::with_capacity(N);
        for i in 0..N {
            let pos = BlockPos::new(
                (i % 16) as i32,
                200 + (i / 256) as i32,
                ((i / 16) % 16) as i32,
            );
            chunk.block_ticks.push(SavedTick {
                name: stone.name().to_string(),
                pos,
                delay: 40,
                priority: 0,
                extra: None,
            });
            chunk.fluid_ticks.push(SavedTick {
                name: water.name().expect("water name").to_string(),
                pos,
                delay: 40,
                priority: 0,
                extra: None,
            });
            positions.push(pos);
        }
        let block_calls = Cell::new(0);
        let fluid_calls = Cell::new(0);
        let keys = PendingTickKeys::from_names(
            &chunk.block_ticks,
            &chunk.fluid_ticks,
            |name| {
                block_calls.set(block_calls.get() + 1);
                Block::from_name(name)
            },
            |name| {
                fluid_calls.set(fluid_calls.get() + 1);
                fluid_from_name(name)
            },
        );
        assert_eq!(block_calls.get(), N, "each saved block name is resolved once");
        assert_eq!(fluid_calls.get(), N, "each saved fluid name is resolved once");
        for &pos in &positions {
            assert!(keys.has_block(pos, stone));
            assert!(keys.has_fluid(pos, water));
        }
        assert_eq!(block_calls.get(), N, "block lookups never reparse saved names");
        assert_eq!(fluid_calls.get(), N, "fluid lookups never reparse saved names");
        let mut level = OfflineLevel::new(
            HeightRange::for_dimension("overworld"),
            "minecraft:overworld",
        )
        .expect("offline level");
        level.world.insert_offline_chunk(chunk);

        for pos in positions {
            assert!(ShapeContext::has_scheduled_block_tick(&level, pos, stone));
            LevelAccess::schedule_block_tick(&mut level, pos, stone, 1, 0);
            assert!(level.world().has_saved_fluid_tick(pos, water));
            LevelAccess::schedule_fluid_tick(&mut level, pos, water, 1);
        }
        assert!(level.world_ticks().blocks.is_empty(), "dormant keys must reject every replayed schedule");
        assert!(level.world_ticks().fluids.is_empty(), "dormant fluid keys must reject every replayed schedule");
    }

    #[test]
    fn parallel_random_ticks_thread_count_deterministic_over_64_chunks() {
        fn run_with_threads(threads: usize) -> (i32, usize) {
            let pool = crate::fork_join::ForkJoinPool::new(threads)
                .expect("build fork-join pool");
            let mut level = OfflineLevel::new(
                HeightRange::OVERWORLD,
                "minecraft:overworld",
            )
            .expect("offline level");
            let farmland = Block::from_name("minecraft:farmland").unwrap().default_state();
            let dirt = Block::from_name("minecraft:dirt").unwrap().default_state();

            // 9x9 = 81 entity-ticking chunks (> 64 parallel threshold).
            // Dry farmland (`moisture=0`) reverts to dirt on its first random tick.
            for cx in -4..=4 {
                for cz in -4..=4 {
                    let cp = ChunkPos::new(cx, cz);
                    let mut chunk = Chunk::new(cp, HeightRange::OVERWORLD);
                    for lx in 0..16 {
                        for lz in 0..16 {
                            chunk.set_block(BlockPos::new(lx, 63, lz), dirt);
                            chunk.set_block(BlockPos::new(lx, 64, lz), farmland);
                        }
                    }
                    chunk.prime_heightmaps();
                    level.world.insert_offline_chunk(chunk);
                }
            }
            level.world.add_dragon_ticket(ChunkPos::new(0, 0), 6);
            level.refresh_tickets();
            let ticking_now = level
                .world
                .tickets()
                .entity_ticking()
                .iter()
                .filter(|&&cp| level.world.is_ticking(cp))
                .count();
            assert!(
                ticking_now >= 81,
                "expected >= 81 entity-ticking chunks, got {ticking_now}"
            );
            level.world_ticks_mut().rand_value = 0x1234_5678;
            level.world_ticks_mut().random = LegacyRandomSource::new(42);

            for _ in 0..40 {
                tick_level_random_parallel(&mut level, &pool);
            }
            let mut changed = 0usize;
            for cx in -4..=4 {
                for cz in -4..=4 {
                    for lx in 0..16 {
                        for lz in 0..16 {
                            let pos = BlockPos::new((cx << 4) + lx, 64, (cz << 4) + lz);
                            if level.world.block_state(pos) != farmland {
                                changed += 1;
                            }
                        }
                    }
                }
            }
            (level.world_ticks().rand_value, changed)
        }

        let (rv2, changed2) = run_with_threads(2);
        let (rv4, changed4) = run_with_threads(4);
        assert_eq!(rv2, rv4, "rand_value must match across worker counts");
        assert_eq!(changed2, changed4, "mutated farmland count must match across worker counts");
        assert!(changed2 > 0, "expected parallel random ticks to dry some farmland");
    }

    #[test]
    fn tiled_parallel_random_ticks_match_across_thread_counts_over_4096_samples() {
        fn run_tiled(threads: usize) -> (i32, usize) {
            let pool = crate::fork_join::ForkJoinPool::new(threads)
                .expect("build fork-join pool");
            let mut level = OfflineLevel::new(HeightRange::OVERWORLD, "minecraft:overworld")
                .expect("offline level");
            // 37x37 = 1369 entity-ticking chunks * default random_tick_speed (3) = 4107 >= 4096
            // -> exercises the tiled parallel path (22 tiles of 64 chunks).
            let farmland = Block::from_name("minecraft:farmland").unwrap().default_state();
            let dirt = Block::from_name("minecraft:dirt").unwrap().default_state();
            for cx in -18..=18 {
                for cz in -18..=18 {
                    let cp = ChunkPos::new(cx, cz);
                    let mut chunk = Chunk::new(cp, HeightRange::OVERWORLD);
                    // Populate one 16-block strip per chunk (fast in debug) so
                    // random ticks hit farmland deterministically across all 22 tiles.
                    for lx in 0..16 {
                        chunk.set_block(BlockPos::new(lx, 63, 0), dirt);
                        chunk.set_block(BlockPos::new(lx, 64, 0), farmland);
                    }
                    chunk.prime_heightmaps();
                    level.world.insert_offline_chunk(chunk);
                }
            }
            level.world.add_dragon_ticket(ChunkPos::new(0, 0), 20);
            level.refresh_tickets();
            level.world_ticks_mut().rand_value = 0x1234_5678;
            level.world_ticks_mut().random = LegacyRandomSource::new(99);
            for _ in 0..20 {
                tick_level_random_parallel(&mut level, &pool);
            }
            let mut changed = 0usize;
            for cx in -18..=18 {
                for cz in -18..=18 {
                    for lx in 0..16 {
                        let pos = BlockPos::new((cx << 4) + lx, 64, cz << 4);
                        if level.world.block_state(pos) != farmland {
                            changed += 1;
                        }
                    }
                }
            }
            (level.world_ticks().rand_value, changed)
        }
        let (rv1, c1) = run_tiled(1);
        let (rv2, c2) = run_tiled(2);
        let (rv4, c4) = run_tiled(4);
        assert_eq!(rv1, rv2);
        assert_eq!(rv2, rv4);
        assert_eq!(c1, c2);
        assert_eq!(c2, c4);
        assert!(c1 > 0);
    }

    #[test]
    fn legacy_flowing_fluid_names_parse_and_schedule_marks_chunk_dirty() {
        assert_eq!(fluid_from_name("minecraft:water"), Some(crate::fluid::FluidKind::WATER));
        assert_eq!(fluid_from_name("minecraft:flowing_water"), Some(crate::fluid::FluidKind::WATER));
        assert_eq!(fluid_from_name("minecraft:lava"), Some(crate::fluid::FluidKind::LAVA));
        assert_eq!(fluid_from_name("minecraft:flowing_lava"), Some(crate::fluid::FluidKind::LAVA));
        assert_eq!(fluid_from_name("minecraft:unknown_fluid"), None);

        let cp = ChunkPos::new(2, -3);
        let pos = BlockPos::new(cp.x * 16 + 4, 80, cp.z * 16 + 5);
        let mut wt = WorldTicks::new();
        assert!(!wt.has_chunk_ticks(cp));
        assert!(wt.schedule_fluid(pos, crate::fluid::FluidKind::LAVA, 30, true));
        assert!(!wt.schedule_fluid(pos, crate::fluid::FluidKind::LAVA, 30, true), "duplicate key ignored");
        assert!(wt.has_chunk_ticks(cp));
    }
}
