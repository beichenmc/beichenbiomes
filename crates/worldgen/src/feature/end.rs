//! `feature/EndSpikeFeature`, `feature/SpikeFeature`,
//! `feature/ChorusPlantFeature`, `feature/EndIslandFeature`,
//! `feature/EndGatewayFeature`, `feature/EndPlatformFeature`,
//! `feature/EndPodiumFeature` + `configurations/{SpikeConfiguration,
//! EndSpikeConfiguration,EndGatewayConfiguration} Java` and the block code they
//! drive (`ChorusFlowerBlock.generatePlant`/`growTreeRecursive`,
//! `ChorusPlantBlock.getStateWithConnections`, `BaseFireBlock.getState`).
//!
//! Entity work — the end crystal `EndSpikeFeature.placeSpike` spawns
//! (`EndSpikeFeature`) — goes through [`FeatureLevel::add_entity`]
//! as a `minecraft:end_crystal` `GeneratedEntity` (the proto chunk's entity
//! list; the live server turns it into a stored entity when the chunk turns
//! `FULL`). The `TheEndGatewayBlockEntity` exit target
//! (`EndGatewayFeature`) is written onto the proto chunk's gateway
//! compound (`exit_portal` / `ExactTeleport`). The block
//! layout is ported in full and the RNG draw the crystal's yaw consumes is
//! preserved in-stream order (`place_end_spike_at`).

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_random::{RandomSource, SingleThreadedRandomSource};
use serde_json::Value;

use crate::feature::blocks::{
    block, block_name, is_air, is_block, is_in_tag, set_prop, set_props, state_from_json,
};
use crate::feature::predicates::BlockPredicate;
use crate::feature::{Direction, FeaturePlaceContext, PosExt, Rng};

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// `Direction.Plane.HORIZONTAL`'s `faces` array (`Direction`):
/// `{NORTH, EAST, SOUTH, WEST}` — the `Plane` order, *not* the enum ordinal
/// order, which is what `getRandomDirection` indexes.
const HORIZONTAL_PLANE: [Direction; 4] = [
    Direction::North,
    Direction::East,
    Direction::South,
    Direction::West,
];

/// `Direction.Plane.getRandomDirection` (`Direction`) →
/// `Util.getRandom(T[], RandomSource)` (`Util`).
fn random_horizontal_direction(random: &mut dyn Rng) -> Direction {
    HORIZONTAL_PLANE[random.next_int_bound(4) as usize]
}

/// `Vec3i.distToLowCornerSqr` (`Vec3i`).
fn dist_to_low_corner_sqr(pos: BlockPos, x: i32, y: i32, z: i32) -> f64 {
    let dx = (pos.x - x) as f64;
    let dy = (pos.y - y) as f64;
    let dz = (pos.z - z) as f64;
    dx * dx + dy * dy + dz * dz
}

/// `Vec3i.closerThan(Vec3i, double)` (`Vec3i`) with `Mth.square`
/// (`Mth`) — a low-corner (not center) distance test.
fn closer_than(pos: BlockPos, other: BlockPos, distance: f64) -> bool {
    dist_to_low_corner_sqr(pos, other.x, other.y, other.z) < distance * distance
}

/// `BlockPos.betweenClosed(a, b)` (`BlockPos`, iterator at
/// `BlockPos`): per-axis min/max normalisation, then `x` fastest,
/// `y`, `z` slowest — the exact order the Java `AbstractIterator` yields.
fn between_closed(a: BlockPos, b: BlockPos) -> impl Iterator<Item = BlockPos> {
    let min_x = a.x.min(b.x);
    let min_y = a.y.min(b.y);
    let min_z = a.z.min(b.z);
    let max_x = a.x.max(b.x);
    let max_y = a.y.max(b.y);
    let max_z = a.z.max(b.z);
    let width = max_x - min_x + 1;
    let height = max_y - min_y + 1;
    let depth = max_z - min_z + 1;
    (0..width * height * depth).map(move |index| {
        let x = index % width;
        let slice = index / width;
        let y = slice % height;
        let z = slice / height;
        BlockPos::new(min_x + x, min_y + y, min_z + z)
    })
}

/// `Boolean` property value for `StateHolder.setValue`.
#[inline]
fn bool_str(value: bool) -> &'static str {
    if value {
        "true"
    } else {
        "false"
    }
}

/// `BlockPos.CODEC` (`BlockPos`): `[x, y, z]`.
fn parse_block_pos(v: &Value) -> Option<BlockPos> {
    let arr = v.as_array()?;
    Some(BlockPos::new(
        arr[0].as_i64()? as i32,
        arr[1].as_i64()? as i32,
        arr[2].as_i64()? as i32,
    ))
}

// ---------------------------------------------------------------------------
// `minecraft:spike` — `SpikeFeature`
// ---------------------------------------------------------------------------

/// `SpikeConfiguration` (`SpikeConfiguration`).
#[derive(Clone, Debug)]
pub struct SpikeConfiguration {
    pub state: BlockState,
    pub can_place_on: BlockPredicate,
    pub can_replace: BlockPredicate,
}

impl SpikeConfiguration {
    /// `SpikeConfiguration.CODEC` (`SpikeConfiguration`).
    pub fn parse(v: &Value) -> Self {
        Self {
            state: state_from_json(&v["state"]),
            can_place_on: BlockPredicate::parse(&v["can_place_on"]),
            can_replace: BlockPredicate::parse(&v["can_replace"]),
        }
    }
}

/// `SpikeFeature.place` (`SpikeFeature`).
pub fn place_spike(ctx: &mut FeaturePlaceContext, config: &SpikeConfiguration) -> bool {
    let mut origin = ctx.origin;
    // `while (level.isEmptyBlock(origin) && origin.getY() > level.getMinY() + 2)`
    // (`SpikeFeature`).
    while is_air(ctx.get_block_state(origin)) && origin.y > ctx.level.min_y() + 2 {
        origin = origin.below(1);
    }
    // `config.canPlaceOn().test(level, origin)` (`SpikeFeature`).
    if !config.can_place_on.test(ctx.level, origin) {
        return false;
    }

    origin = origin.above(ctx.random.next_int_bound(4));
    let height = ctx.random.next_int_bound(4) + 7;
    let width = height / 4 + ctx.random.next_int_bound(2);
    if width > 1 && ctx.random.next_int_bound(60) == 0 {
        origin = origin.above(10 + ctx.random.next_int_bound(30));
    }

    // `for (int yOff = 0; yOff < height; yOff++)` (`SpikeFeature`).
    for y_off in 0..height {
        // `(1.0F - (float)yOff / height) * width` (`SpikeFeature`).
        let scale = (1.0f32 - (y_off as f32 / height as f32)) * width as f32;
        // `Mth.ceil(scale)` (`Mth`).
        let new_width = libm::ceilf(scale) as i32;

        for xo in -new_width..=new_width {
            // `float dx = Mth.abs(xo) - 0.25F` (`SpikeFeature`).
            let dx = xo.wrapping_abs() as f32 - 0.25;
            for zo in -new_width..=new_width {
                let dz = zo.wrapping_abs() as f32 - 0.25;
                // Java `&&` short-circuits: `random.nextFloat()` is only drawn
                // when the shape test passed (`SpikeFeature`).
                if (xo == 0 && zo == 0 || !(dx * dx + dz * dz > scale * scale))
                    && (xo != -new_width
                        && xo != new_width
                        && zo != -new_width
                        && zo != new_width
                        || !(ctx.random.next_float() > 0.75))
                {
                    let positive_offset = origin.offset(xo, y_off, zo);
                    let state = ctx.get_block_state(positive_offset);
                    if is_air(state) || config.can_replace.test(ctx.level, positive_offset) {
                        // `this.setBlock(level, positiveOffset, config.state())`
                        // (`SpikeFeature`).
                        ctx.set_block(positive_offset, config.state);
                    }

                    if y_off != 0 && new_width > 1 {
                        let negative_offset = origin.offset(xo, -y_off, zo);
                        let state = ctx.get_block_state(negative_offset);
                        if is_air(state) || config.can_replace.test(ctx.level, negative_offset) {
                            ctx.set_block(negative_offset, config.state);
                        }
                    }
                }
            }
        }
    }

    // `int pillarWidth = width - 1;` clamped to `0..=1`
    // (`SpikeFeature`).
    let mut pillar_width = width - 1;
    if pillar_width < 0 {
        pillar_width = 0;
    } else if pillar_width > 1 {
        pillar_width = 1;
    }

    for xo in -pillar_width..=pillar_width {
        for zo in -pillar_width..=pillar_width {
            let mut cursor = origin.offset(xo, -1, zo);
            let mut run_length = 50;
            if xo.wrapping_abs() == 1 && zo.wrapping_abs() == 1 {
                run_length = ctx.random.next_int_bound(5);
            }

            while cursor.y > 50 {
                let state = ctx.get_block_state(cursor);
                if !is_air(state) && !config.can_replace.test(ctx.level, cursor) && state != config.state
                {
                    break;
                }

                ctx.set_block(cursor, config.state);
                cursor = cursor.below(1);
                // `if (--runLength <= 0)` (`SpikeFeature`).
                run_length -= 1;
                if run_length <= 0 {
                    cursor = cursor.offset(0, -(ctx.random.next_int_bound(5) + 1), 0);
                    run_length = ctx.random.next_int_bound(5);
                }
            }
        }
    }

    true
}

// ---------------------------------------------------------------------------
// `minecraft:end_spike` — `EndSpikeFeature`
// ---------------------------------------------------------------------------

/// `EndSpikeFeature.EndSpike` (`EndSpikeFeature`).
#[derive(Clone, Debug)]
pub struct EndSpike {
    pub center_x: i32,
    pub center_z: i32,
    pub radius: i32,
    pub height: i32,
    pub guarded: bool,
}

impl EndSpike {
    /// `EndSpike.CODEC` (`EndSpikeFeature`) — every field is
    /// `orElse`-defaulted (`centerX`/`centerZ`/`radius`/`height` → 0,
    /// `guarded` → false).
    pub fn parse(v: &Value) -> Self {
        Self {
            center_x: v["centerX"].as_i64().unwrap_or(0) as i32,
            center_z: v["centerZ"].as_i64().unwrap_or(0) as i32,
            radius: v["radius"].as_i64().unwrap_or(0) as i32,
            height: v["height"].as_i64().unwrap_or(0) as i32,
            guarded: v["guarded"].as_bool().unwrap_or(false),
        }
    }

    /// `EndSpike.isCenterWithinChunk` (`EndSpikeFeature`) with
    /// `SectionPos.blockToSectionCoord` = `coord >> 4`.
    fn is_center_within_chunk(&self, chunk_origin: BlockPos) -> bool {
        (chunk_origin.x >> 4) == (self.center_x >> 4)
            && (chunk_origin.z >> 4) == (self.center_z >> 4)
    }
}

/// `EndSpikeConfiguration` (`EndSpikeConfiguration`).
#[derive(Clone, Debug)]
pub struct EndSpikeConfiguration {
    pub crystal_invulnerable: bool,
    pub spikes: Vec<EndSpike>,
    /// `crystal_beam_target` — consumed only by the skipped end-crystal entity.
    pub crystal_beam_target: Option<BlockPos>,
}

impl EndSpikeConfiguration {
    /// `EndSpikeConfiguration.CODEC` (`EndSpikeConfiguration`).
    pub fn parse(v: &Value) -> Self {
        Self {
            crystal_invulnerable: v["crystal_invulnerable"].as_bool().unwrap_or(false),
            spikes: v["spikes"]
                .as_array()
                .map(|list| list.iter().map(EndSpike::parse).collect())
                .unwrap_or_default(),
            crystal_beam_target: v.get("crystal_beam_target").and_then(parse_block_pos),
        }
    }
}

/// `EndSpikeFeature.getSpikesForLevel` (`EndSpikeFeature`) +
/// `SpikeCacheLoader.load` (`EndSpikeFeature`).
///
/// Vanilla memoises the result in `SPIKE_CACHE` (`EndSpikeFeature`,
/// keyed by the masked seed long); that is pure memoisation, so the port
/// computes the same list directly. The dragon-fight callers
/// (`EnderDragonFight`, `DragonRespawnStage`) only need
/// the `EndSpike` records; `EndSpike.getTopBoundingBox`'s AABB is not ported
/// because it exists purely for their entity queries.
pub fn get_spikes_for_level(seed: i64) -> Vec<EndSpike> {
    let mut random = RandomSource::SingleThreaded(SingleThreadedRandomSource::new(seed));
    // `long key = random.nextLong() & 65535L;` (`EndSpikeFeature`).
    let key = random.next_long() & 65535;
    spikes_for_key(key)
}

/// `SpikeCacheLoader.load` (`EndSpikeFeature`).
fn spikes_for_key(key: i64) -> Vec<EndSpike> {
    let mut random = RandomSource::SingleThreaded(SingleThreadedRandomSource::new(key));

    // `Util.toShuffledList(IntStream.range(0, 10), random)`
    // (`Util`): `IntArrayList.wrap([0..9])` then the descending
    // Fisher-Yates loop `for (int i = size; i > 1; i--) swap(i-1, nextInt(i))`.
    let mut sizes: [i32; 10] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    for i in (2..=sizes.len()).rev() {
        let swap_to = random.next_int_bound(i as i32) as usize;
        sizes.swap(i - 1, swap_to);
    }

    let mut result = Vec::with_capacity(10);
    for (i, size) in sizes.iter().enumerate() {
        // `Mth.floor(42.0 * Math.cos(...))` / `Math.sin(...)`
        // (`EndSpikeFeature`).
        let angle = 2.0 * (-3.141592653589793 + 0.3141592653589793 * i as f64);
        let x = crate::mth::floor(42.0 * libm::cos(angle));
        let z = crate::mth::floor(42.0 * libm::sin(angle));
        let size = *size;
        let radius = 2 + size / 3;
        let height = 76 + size * 3;
        let guarded = size == 1 || size == 2;
        result.push(EndSpike {
            center_x: x,
            center_z: z,
            radius,
            height,
            guarded,
        });
    }
    result
}

/// `EndSpikeFeature.place` (`EndSpikeFeature`).
pub fn place_end_spike(ctx: &mut FeaturePlaceContext, config: &EndSpikeConfiguration) -> bool {
    let origin = ctx.origin;
    let generated;
    // `if (spikes.isEmpty()) spikes = getSpikesForLevel(level)`
    // (`EndSpikeFeature`).
    let spikes: &[EndSpike] = if config.spikes.is_empty() {
        generated = get_spikes_for_level(ctx.worldgen.seed);
        &generated
    } else {
        &config.spikes
    };

    for spike in spikes {
        if spike.is_center_within_chunk(origin) {
            place_end_spike_at(ctx, spike);
        }
    }

    true
}

/// `EndSpikeFeature.placeSpike` (`EndSpikeFeature`).
fn place_end_spike_at(ctx: &mut FeaturePlaceContext, spike: &EndSpike) {
    let radius = spike.radius;

    for pos in between_closed(
        BlockPos::new(
            spike.center_x - radius,
            ctx.level.min_y(),
            spike.center_z - radius,
        ),
        BlockPos::new(
            spike.center_x + radius,
            spike.height + 10,
            spike.center_z + radius,
        ),
    ) {
        // `pos.distToLowCornerSqr(centerX, pos.getY(), centerZ) <= radius*radius + 1
        //  && pos.getY() < spike.getHeight()` (`EndSpikeFeature`).
        if dist_to_low_corner_sqr(pos, spike.center_x, pos.y, spike.center_z)
            <= (radius * radius + 1) as f64
            && pos.y < spike.height
        {
            ctx.set_block(pos, block("minecraft:obsidian"));
        } else if pos.y > 65 {
            ctx.set_block(pos, block("minecraft:air"));
        }
    }

    // Guarded spikes get their 5×5×4 iron-bar cage (`EndSpikeFeature`).
    if spike.guarded {
        for dx in -2..=2 {
            for dz in -2..=2 {
                for dy in 0..=3 {
                    let is_x_side = (dx as i32).wrapping_abs() == 2;
                    let is_z_side = (dz as i32).wrapping_abs() == 2;
                    let top = dy == 3;
                    if is_x_side || is_z_side || top {
                        let x_edge = dx == -2 || dx == 2 || top;
                        let z_edge = dz == -2 || dz == 2 || top;
                        // `Blocks.IRON_BARS.defaultBlockState()
                        //  .setValue(NORTH, ...)` chain (`EndSpikeFeature`).
                        let state = set_props(
                            block("minecraft:iron_bars"),
                            &[
                                ("north", bool_str(x_edge && dz != -2)),
                                ("south", bool_str(x_edge && dz != 2)),
                                ("west", bool_str(z_edge && dx != -2)),
                                ("east", bool_str(z_edge && dx != 2)),
                            ],
                        );
                        ctx.set_block(
                            BlockPos::new(
                                spike.center_x + dx,
                                spike.height + dy,
                                spike.center_z + dz,
                            ),
                            state,
                        );
                    }
                }
            }
        }
    }

    // `EntityType.END_CRYSTAL.create(...)` + `snapTo(...)`
    // (`EndSpikeFeature`): `create` never returns null for
    // `END_CRYSTAL`, so vanilla always reaches the two block writes below.
    // `addFreshEntity` queues the entity onto the proto chunk
    // (`ProtoChunk.addEntity` → `Entity.save`); the world load instantiates
    // it (`ChunkStatusTasks.postLoadProtoChunk` →
    // `beichen_world::chunkgen::generated_entities`). The NBT carries the
    // fields the port's loader reads back beyond `Pos`
    // (`beichen_player::entity::nbt`): `Rotation` = the `snapTo` yaw, and
    // the vanilla `ShowBottom` default. No beam target and not invulnerable —
    // the worldgen `end_spike` config sets neither (`EndFeatures`).
    let yaw = ctx.random.next_float() * 360.0;
    let mut tag = mc_nbt::Compound::new();
    tag.insert(
        "Rotation",
        mc_nbt::Tag::List(mc_nbt::List::from_vec(vec![
            mc_nbt::Tag::Float(yaw),
            mc_nbt::Tag::Float(0.0),
        ])),
    );
    tag.put_bool("ShowBottom", true);
    ctx.level.add_entity(
        (spike.center_x >> 4, spike.center_z >> 4),
        crate::structure::world::GeneratedEntity {
            type_id: "minecraft:end_crystal".to_string(),
            x: spike.center_x as f64 + 0.5,
            y: spike.height as f64 + 1.0,
            z: spike.center_z as f64 + 0.5,
            nbt: Some(tag),
        },
    );
    // `endCrystal.blockPosition()` of the snap target
    // `(centerX + 0.5, height + 1, centerZ + 0.5)` = `BlockPos.containing` =
    // floor of each coordinate (`EndSpikeFeature`).
    let crystal_pos = BlockPos::new(spike.center_x, spike.height + 1, spike.center_z);
    ctx.set_block(crystal_pos.below(1), block("minecraft:bedrock"));
    let fire = crystal_fire_state(ctx, crystal_pos);
    ctx.set_block(crystal_pos, fire);
}

/// `BaseFireBlock.getState` (`BaseFireBlock`), reached from
/// `FireBlock.getState(level, crystalPos)` (`EndSpikeFeature`).
///
/// `SoulFireBlock.canSurviveOnBlock` (`SoulFireBlock`) is the
/// `SOUL_FIRE_BASE_BLOCKS` tag test. Otherwise vanilla runs
/// `FireBlock.getStateForPlacement` (`FireBlock`), which returns
/// `fire`'s default state whenever the block below burns or is sturdy upward;
/// here the block below is the `bedrock` written on the previous line
/// (`EndSpikeFeature`), which is non-flammable and sturdy upward in
/// vanilla too, so vanilla also takes the `defaultBlockState()` branch. The
/// flammability table `FireBlock.canBurn` consults (`setFlammable`,
/// `FireBlock+`) is not carried by this crate, which is why only the
/// soul-fire branch is spelled out here.
fn crystal_fire_state(ctx: &FeaturePlaceContext, pos: BlockPos) -> BlockState {
    let below_state = ctx.get_block_state(pos.below(1));
    if is_in_tag(below_state, "minecraft:soul_fire_base_blocks") {
        return block("minecraft:soul_fire");
    }
    block("minecraft:fire")
}

// ---------------------------------------------------------------------------
// `minecraft:chorus_plant` — `ChorusPlantFeature`
// ---------------------------------------------------------------------------

/// `ChorusPlantFeature.place` (`ChorusPlantFeature`).
pub fn place_chorus_plant(ctx: &mut FeaturePlaceContext) -> bool {
    let origin = ctx.origin;
    if is_air(ctx.get_block_state(origin))
        && is_in_tag(
            ctx.get_block_state(origin.below(1)),
            "minecraft:supports_chorus_plant",
        )
    {
        // `ChorusFlowerBlock.generatePlant(level, origin, random, 8)`
        // (`ChorusPlantFeature`).
        generate_chorus_plant(ctx, origin, 8);
        true
    } else {
        false
    }
}

/// `ChorusFlowerBlock.generatePlant` (`ChorusFlowerBlock`).
fn generate_chorus_plant(
    ctx: &mut FeaturePlaceContext,
    target: BlockPos,
    max_horizontal_spread: i32,
) {
    let plant = block("minecraft:chorus_plant");
    // `level.setBlock(target, getStateWithConnections(...), 2)`
    // (`ChorusFlowerBlock`).
    let state = chorus_state_with_connections(ctx, target, plant);
    ctx.level.set_block(target, state, 2);
    grow_chorus_tree_recursive(ctx, target, target, max_horizontal_spread, 0);
}

/// `ChorusFlowerBlock.growTreeRecursive` (`ChorusFlowerBlock`).
fn grow_chorus_tree_recursive(
    ctx: &mut FeaturePlaceContext,
    current: BlockPos,
    start_pos: BlockPos,
    max_horizontal_spread: i32,
    depth: i32,
) {
    let plant = block("minecraft:chorus_plant");
    // `int height = random.nextInt(4) + 1; if (depth == 0) height++;`
    // (`ChorusFlowerBlock`).
    let mut height = ctx.random.next_int_bound(4) + 1;
    if depth == 0 {
        height += 1;
    }

    for i in 0..height {
        let target = current.offset(0, i + 1, 0);
        if !chorus_all_neighbors_empty(ctx, target, None) {
            return;
        }

        let state = chorus_state_with_connections(ctx, target, plant);
        ctx.level.set_block(target, state, 2);
        let below = target.below(1);
        let below_state = chorus_state_with_connections(ctx, below, plant);
        ctx.level.set_block(below, below_state, 2);
    }

    let mut placed_stem = false;
    if depth < 4 {
        // `int stems = random.nextInt(4); if (depth == 0) stems++;`
        // (`ChorusFlowerBlock`).
        let mut stems = ctx.random.next_int_bound(4);
        if depth == 0 {
            stems += 1;
        }

        for _ in 0..stems {
            let direction = random_horizontal_direction(ctx.random);
            let target = current.offset(0, height, 0).relative(direction);
            if (target.x - start_pos.x).wrapping_abs() < max_horizontal_spread
                && (target.z - start_pos.z).wrapping_abs() < max_horizontal_spread
                && is_air(ctx.get_block_state(target))
                && is_air(ctx.get_block_state(target.below(1)))
                && chorus_all_neighbors_empty(ctx, target, Some(direction.opposite()))
            {
                placed_stem = true;
                let stem_state = chorus_state_with_connections(ctx, target, plant);
                ctx.level.set_block(target, stem_state, 2);
                let opposite = target.relative(direction.opposite());
                let opposite_state = chorus_state_with_connections(ctx, opposite, plant);
                ctx.level.set_block(opposite, opposite_state, 2);
                grow_chorus_tree_recursive(ctx, target, start_pos, max_horizontal_spread, depth + 1);
            }
        }
    }

    if !placed_stem {
        // `level.setBlock(current.above(height), CHORUS_FLOWER.defaultBlockState()
        //  .setValue(AGE, 5), 2)` (`ChorusFlowerBlock`,
        // `DEAD_AGE` at `ChorusFlowerBlock`).
        let flower = set_prop(block("minecraft:chorus_flower"), "age", "5");
        ctx.level.set_block(current.above(height), flower, 2);
    }
}

/// `ChorusPlantBlock.getStateWithConnections` (`ChorusPlantBlock`).
///
/// `trySetValue` (`StateHolder.trySetValue`) is `setValue` guarded by property
/// presence; `chorus_plant` carries all six properties, so `set_props` is the
/// same thing. Reads happen in the vanilla order (below, above, north, east,
/// south, west) against the level as it stands at this call.
fn chorus_state_with_connections(
    ctx: &FeaturePlaceContext,
    pos: BlockPos,
    default_state: BlockState,
) -> BlockState {
    let down = ctx.get_block_state(pos.below(1));
    let up = ctx.get_block_state(pos.above(1));
    let north = ctx.get_block_state(pos.north(1));
    let east = ctx.get_block_state(pos.east(1));
    let south = ctx.get_block_state(pos.south(1));
    let west = ctx.get_block_state(pos.west(1));
    let plant = block_name(default_state);
    // `down.is(block) || down.is(Blocks.CHORUS_FLOWER)` for every face, plus
    // `SUPPORTS_CHORUS_PLANT` for the down face (`ChorusPlantBlock`).
    let connects = |state: BlockState| is_block(state, plant) || is_block(state, "minecraft:chorus_flower");
    set_props(
        default_state,
        &[
            (
                "down",
                bool_str(connects(down) || is_in_tag(down, "minecraft:supports_chorus_plant")),
            ),
            ("up", bool_str(connects(up))),
            ("north", bool_str(connects(north))),
            ("east", bool_str(connects(east))),
            ("south", bool_str(connects(south))),
            ("west", bool_str(connects(west))),
        ],
    )
}

/// `ChorusFlowerBlock.allNeighborsEmpty` (`ChorusFlowerBlock`).
fn chorus_all_neighbors_empty(
    ctx: &FeaturePlaceContext,
    pos: BlockPos,
    ignore: Option<Direction>,
) -> bool {
    for direction in HORIZONTAL_PLANE {
        if Some(direction) != ignore && !is_air(ctx.get_block_state(pos.relative(direction))) {
            return false;
        }
    }
    true
}

// ---------------------------------------------------------------------------
// `minecraft:end_island` — `EndIslandFeature`
// ---------------------------------------------------------------------------

/// `EndIslandFeature.place` (`EndIslandFeature`).
pub fn place_end_island(ctx: &mut FeaturePlaceContext) -> bool {
    let origin = ctx.origin;
    // `float size = random.nextInt(3) + 4.0F;` (`EndIslandFeature`).
    let mut size = ctx.random.next_int_bound(3) as f32 + 4.0;

    // `for (int y = 0; size > 0.5F; y--)` (`EndIslandFeature`).
    let mut y = 0;
    while size > 0.5 {
        // `Mth.floor(-size)` (`Mth`) / `Mth.ceil(size)`
        // (`Mth`).
        let min = crate::mth::floor_f32(-size);
        let max = libm::ceilf(size) as i32;
        for x in min..=max {
            for z in min..=max {
                // `x * x + z * z <= (size + 1.0F) * (size + 1.0F)`
                // (`EndIslandFeature`).
                if (x * x + z * z) as f32 <= (size + 1.0) * (size + 1.0) {
                    ctx.set_block(origin.offset(x, y, z), block("minecraft:end_stone"));
                }
            }
        }

        // `size -= random.nextInt(2) + 0.5F;` (`EndIslandFeature`).
        size -= ctx.random.next_int_bound(2) as f32 + 0.5;
        y -= 1;
    }

    true
}

// ---------------------------------------------------------------------------
// `minecraft:end_gateway` — `EndGatewayFeature`
// ---------------------------------------------------------------------------

/// `EndGatewayConfiguration` (`EndGatewayConfiguration`).
#[derive(Clone, Debug)]
pub struct EndGatewayConfiguration {
    pub exit: Option<BlockPos>,
    pub exact: bool,
}

impl EndGatewayConfiguration {
    /// `EndGatewayConfiguration.CODEC` (`EndGatewayConfiguration`).
    pub fn parse(v: &Value) -> Self {
        Self {
            exit: v.get("exit").and_then(parse_block_pos),
            exact: v["exact"].as_bool().unwrap_or(false),
        }
    }
}

/// `EndGatewayFeature.place` (`EndGatewayFeature`).
pub fn place_end_gateway(ctx: &mut FeaturePlaceContext, config: &EndGatewayConfiguration) -> bool {
    let origin = ctx.origin;

    for pos in between_closed(origin.offset(-1, -2, -1), origin.offset(1, 2, 1)) {
        let same_x = pos.x == origin.x;
        let same_y = pos.y == origin.y;
        let same_z = pos.z == origin.z;
        let end = (pos.y - origin.y).wrapping_abs() == 2;
        if same_x && same_y && same_z {
            // `this.setBlock(level, immutable, END_GATEWAY.defaultBlockState())`
            // (`EndGatewayFeature`).
            ctx.set_block(pos, block("minecraft:end_gateway"));
        } else if same_y {
            ctx.set_block(pos, block("minecraft:air"));
        } else if end && same_x && same_z {
            ctx.set_block(pos, block("minecraft:bedrock"));
        } else if (same_x || same_z) && !end {
            ctx.set_block(pos, block("minecraft:bedrock"));
        } else {
            ctx.set_block(pos, block("minecraft:air"));
        }
    }

    // `config.getExit().ifPresent(exit -> { if (level.getBlockEntity(origin)
    // instanceof TheEndGatewayBlockEntity g) g.setExitPosition(exit,
    // config.isExitExact()); })` (`EndGatewayFeature`): stored on the proto
    // chunk's gateway compound in its saved shape (`exit_portal` int array,
    // `ExactTeleport` byte), which the live gateway loads.
    if let Some(exit) = config.exit {
        if let Some(tag) = ctx.level.block_entity_nbt_mut(origin) {
            write_gateway_exit(tag, exit, config.exact);
        }
    }

    true
}

/// `TheEndGatewayBlockEntity.setExitPosition(exit, exact)` in its
/// `saveAdditional` form.
pub(crate) fn write_gateway_exit(tag: &mut mc_nbt::Compound, exit: BlockPos, exact: bool) {
    tag.insert("exit_portal", mc_nbt::Tag::IntArray(vec![exit.x, exit.y, exit.z]));
    if exact {
        tag.insert("ExactTeleport", mc_nbt::Tag::Byte(1));
    } else {
        tag.remove("ExactTeleport");
    }
}

// ---------------------------------------------------------------------------
// `minecraft:end_platform` — `EndPlatformFeature`
// ---------------------------------------------------------------------------

/// `EndPlatformFeature.place` (`EndPlatformFeature`).
pub fn place_end_platform(ctx: &mut FeaturePlaceContext) -> bool {
    let origin = ctx.origin;
    create_end_platform(ctx, origin);
    true
}

/// `EndPlatformFeature.createEndPlatform` (`EndPlatformFeature`).
///
/// Vanilla's `dropResources` parameter is only `true` on the runtime path
/// (`EndPortalBlock`); the feature path always passes `false`
/// (`EndPlatformFeature`), so no `destroyBlock` call is needed here.
fn create_end_platform(ctx: &mut FeaturePlaceContext, origin: BlockPos) {
    for dz in -2..=2 {
        for dx in -2..=2 {
            for dy in -1..3 {
                let pos = origin.offset(dx, dy, dz);
                // `Block block = dy == -1 ? Blocks.OBSIDIAN : Blocks.AIR;`
                // (`EndPlatformFeature`).
                let target = if dy == -1 {
                    block("minecraft:obsidian")
                } else {
                    block("minecraft:air")
                };
                // `if (!newLevel.getBlockState(blockPos).is(block))` then
                // `setBlock(blockPos, block.defaultBlockState(), 3)`
                // (`EndPlatformFeature`).
                if !is_block(ctx.get_block_state(pos), block_name(target)) {
                    ctx.set_block(pos, target);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// `end_podium` — `EndPodiumFeature`
// ---------------------------------------------------------------------------

/// `EndPodiumFeature.place` with the `active = false` instance
/// (`EndPodiumFeature`, `29-72`).
pub fn place_end_podium(ctx: &mut FeaturePlaceContext) -> bool {
    place_end_podium_inner(ctx, false)
}

/// `EndPodiumFeature.place` with the `active = true` instance — the exit
/// portal built by `EnderDragonFight` (`EnderDragonFight`).
pub fn place_end_podium_active(ctx: &mut FeaturePlaceContext) -> bool {
    place_end_podium_inner(ctx, true)
}

/// `EndPodiumFeature.place` (`EndPodiumFeature`).
fn place_end_podium_inner(ctx: &mut FeaturePlaceContext, active: bool) -> bool {
    let origin = ctx.origin;

    // `BlockPos.betweenClosed(origin ± (4, {1, 32}, 4))`
    // (`EndPodiumFeature`).
    for pos in between_closed(origin.offset(-4, -1, -4), origin.offset(4, 32, 4)) {
        // `pos.closerThan(origin, 2.5)` / `pos.closerThan(origin, 3.5)`
        // (`EndPodiumFeature`).
        let inside_rim = closer_than(pos, origin, 2.5);
        if inside_rim || closer_than(pos, origin, 3.5) {
            if pos.y < origin.y {
                if inside_rim {
                    ctx.set_block(pos, block("minecraft:bedrock"));
                } else {
                    // The inner `else if (pos.getY() < origin.getY())` is
                    // always true in this branch (`EndPodiumFeature`).
                    if active {
                        podium_drop_previous_and_set(ctx, pos, "minecraft:end_stone");
                    } else {
                        ctx.set_block(pos, block("minecraft:end_stone"));
                    }
                }
            } else if pos.y > origin.y {
                if active {
                    podium_drop_previous_and_set(ctx, pos, "minecraft:air");
                } else {
                    ctx.set_block(pos, block("minecraft:air"));
                }
            } else if !inside_rim {
                ctx.set_block(pos, block("minecraft:bedrock"));
            } else if active {
                podium_drop_previous_and_set(ctx, pos, "minecraft:end_portal");
            } else {
                ctx.set_block(pos, block("minecraft:air"));
            }
        }
    }

    // `for (int y = 0; y < 4; y++) setBlock(origin.above(y), BEDROCK)`
    // (`EndPodiumFeature`).
    for y in 0..4 {
        ctx.set_block(origin.offset(0, y, 0), block("minecraft:bedrock"));
    }

    // `centerOfPillar.relative(face)` with `WALL_TORCH.setValue(FACING, face)`
    // (`EndPodiumFeature`).
    let center_of_pillar = origin.offset(0, 2, 0);
    for face in HORIZONTAL_PLANE {
        ctx.set_block(
            center_of_pillar.relative(face),
            set_prop(block("minecraft:wall_torch"), "facing", face.name()),
        );
    }

    true
}

/// `EndPodiumFeature.dropPreviousAndSetBlock` (`EndPodiumFeature`).
///
/// `level.destroyBlock(pos, true, null)` (`EndPodiumFeature`) drops the
/// replaced block and clears its block entity; the FEATURES stage has no item
/// or block-entity store, so only the replacement write is performed.
fn podium_drop_previous_and_set(ctx: &mut FeaturePlaceContext, pos: BlockPos, name: &str) {
    if !is_block(ctx.get_block_state(pos), name) {
        ctx.set_block(pos, block(name));
    }
}
