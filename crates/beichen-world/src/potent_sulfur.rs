//! Potent sulfur geyser — port of
//! `PotentSulfurBlock` and its block
//! entity `PotentSulfurBlockEntity`
//! (26.2).
//!
//! Runtime state lives in [`World::potent_sulfurs`], the per-level BE list
//! (the beehive convention, `beehive.rs`), and persists through the chunk's
//! stored BE compound (`countdown`, `PotentSulfurBlockEntity`).
//! The eruption launch, the noxious-gas nausea effect and the countdown
//! write-back are host-side (`beichen-server`'s `gameplay::potent_sulfur`);
//! this module owns the wet-state machine (`validBlockState`), the
//! source-block scan and the BE storage.

use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, Vec3};
use mc_nbt::{Compound, Tag};
use mc_physics::clip::{self, FluidMode, ShapeMode};
use mc_physics::FnGetter;

use crate::access::LevelAccess;
use crate::blocks;
use crate::state::World;

/// `PotentSulfurBlock.ALLOWED_WATER_BLOCKS_ABOVE` (`PotentSulfurBlock`).
pub const ALLOWED_WATER_BLOCKS_ABOVE: i32 = 4;
/// `PotentSulfurBlockEntity.EFFECT_APPLICATION_FREQUENCY_TICKS`.
pub const EFFECT_APPLICATION_FREQUENCY_TICKS: i64 = 10;
/// `PotentSulfurBlockEntity.EFFECT_DURATION_IN_TICKS` (4 s).
pub const EFFECT_DURATION_IN_TICKS: i32 = 80;
/// `PotentSulfurBlockEntity.EFFECT_RANGE`.
pub const EFFECT_RANGE: f64 = 3.0;
/// `PotentSulfurBlockEntity.PARTICLE_FREQUENCY_TICKS` — the client
/// plume/gas cadence (unmodelled client visuals, see the coverage note).
pub const PARTICLE_FREQUENCY_TICKS: i64 = 20;
/// `PotentSulfurBlockEntity.SOUND_FREQUENCY_TICKS`.
pub const SOUND_FREQUENCY_TICKS: i64 = 40;
/// `PotentSulfurBlockEntity.GEYSER_BASE_LAUNCH_SPEED`: the upward
/// speed above which an entity is not boosted again.
pub const GEYSER_BASE_LAUNCH_SPEED: f64 = 0.3;
/// `PotentSulfurBlockEntity.GEYSER_LAUNCH_FORCE`.
pub const GEYSER_LAUNCH_FORCE: f64 = 0.2;
/// `PotentSulfurBlockEntity.GEYSER_SALT`.
pub const GEYSER_SALT: i64 = -904011478;

/// `PotentSulfurBlock.STATE` (`PotentSulfurBlock`) values
/// (`PotentSulfurState`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PotentSulfurState {
    /// `DRY`.
    Dry,
    /// `WET`.
    Wet,
    /// `DORMANT`.
    Dormant,
    /// `ERUPTING`.
    Erupting,
    /// `CONTINUOUS`.
    Continuous,
}

impl PotentSulfurState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dry => "dry",
            Self::Wet => "wet",
            Self::Dormant => "dormant",
            Self::Erupting => "erupting",
            Self::Continuous => "continuous",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "dry" => Self::Dry,
            "wet" => Self::Wet,
            "dormant" => Self::Dormant,
            "erupting" => Self::Erupting,
            "continuous" => Self::Continuous,
            _ => return None,
        })
    }
}

/// The `state` property of `minecraft:potent_sulfur`.
pub fn sulfur_state(state: BlockState) -> PotentSulfurState {
    blocks::prop(state, "potent_sulfur_state")
        .and_then(PotentSulfurState::parse)
        .unwrap_or(PotentSulfurState::Dry)
}

/// `PotentSulfurBlockEntity` runtime state (`waitingCountdown` +
/// `eruptionTick`, `PotentSulfurBlockEntity`).
#[derive(Clone, Copy, Debug)]
pub struct PotentSulfur {
    /// `waitingCountdown` — `-1` means "recompute on the next
    /// countdown tick" (`resetCountdown`).
    pub waiting_countdown: i32,
    /// `eruptionTick` — the game time of the last `triggerEvent`
    ///  or level attach (`setLevel`); the client
    /// plume tickers phase-lock on it. Not persisted (`saveAdditional`
    /// writes only `countdown`).
    pub eruption_tick: i64,
}

impl Default for PotentSulfur {
    fn default() -> Self {
        Self::empty()
    }
}

impl PotentSulfur {
    pub fn empty() -> Self {
        Self { waiting_countdown: -1, eruption_tick: -1 }
    }

    /// `loadAdditional`: `countdown` when present.
    pub fn from_nbt(tag: &Compound) -> Self {
        let mut sulfur = Self::empty();
        sulfur.load_from_nbt(tag);
        sulfur
    }

    /// Load only the countdown; the client plume's `eruptionTick` is transient.
    pub fn load_from_nbt(&mut self, tag: &Compound) {
        if let Some(countdown) = tag.get_int("countdown") {
            self.waiting_countdown = countdown;
        }
    }

    /// `saveAdditional`: `countdown` only.
    pub fn to_nbt(&self) -> Compound {
        let mut tag = Compound::new();
        tag.insert("countdown", Tag::Int(self.waiting_countdown));
        tag
    }

    /// `resetCountdown`.
    pub fn reset_countdown(&mut self) {
        self.waiting_countdown = -1;
    }

    /// `setLevel`: the first attach stamps `eruptionTick`.
    pub fn on_level_attach(&mut self, game_time: i64) {
        if self.eruption_tick == -1 {
            self.eruption_tick = game_time;
        }
    }
}

/// Write the `countdown` value into the chunk BE compound
/// (`saveAdditional`, `PotentSulfurBlockEntity`).
pub fn persist(world: &mut World, pos: BlockPos, ps: &PotentSulfur, block_id: &str) {
    let mut tag = world.block_entity(pos).cloned().unwrap_or_else(Compound::new);
    if tag.get_str("id").is_none() {
        tag.insert("id", Tag::String(block_id.to_string()));
    }
    tag.insert("x", Tag::Int(pos.x));
    tag.insert("y", Tag::Int(pos.y));
    tag.insert("z", Tag::Int(pos.z));
    tag.insert("countdown", Tag::Int(ps.waiting_countdown));
    world.set_block_entity(pos, tag);
}

impl World {
    /// Register the potent-sulfur BE at `pos` if missing, loading from NBT.
    pub fn ensure_potent_sulfur(&mut self, pos: BlockPos) {
        if self.potent_sulfurs.iter().any(|(p, _)| *p == pos) {
            return;
        }
        let ps = self.block_entity(pos).map(PotentSulfur::from_nbt).unwrap_or_else(PotentSulfur::empty);
        self.potent_sulfurs.push((pos, ps));
    }

    pub fn remove_potent_sulfur(&mut self, pos: BlockPos) {
        self.potent_sulfurs.retain(|(p, _)| *p != pos);
    }

    pub fn potent_sulfur(&self, pos: BlockPos) -> Option<&PotentSulfur> {
        self.potent_sulfurs.iter().find(|(p, _)| *p == pos).map(|(_, ps)| ps)
    }

    pub fn potent_sulfur_mut(&mut self, pos: BlockPos) -> Option<&mut PotentSulfur> {
        self.potent_sulfurs.iter_mut().find(|(p, _)| *p == pos).map(|(_, ps)| ps)
    }

    /// Scan a freshly loaded chunk for potent-sulfur BEs.
    pub fn register_potent_sulfurs_in_chunk(&mut self, chunk: mc_data::math::ChunkPos) {
        let tags: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| {
                        t.get_str("id").is_some_and(|id| {
                            matches!(id, "minecraft:potent_sulfur" | "potent_sulfur")
                        })
                    })
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (p, tag) in tags {
            if self.potent_sulfurs.iter().any(|(q, _)| *q == p) {
                continue;
            }
            self.potent_sulfurs.push((p, PotentSulfur::from_nbt(&tag)));
        }
    }

    /// Persist + drop potent-sulfur BEs whose chunk is about to unload.
    pub fn unload_potent_sulfurs_in_chunk(&mut self, chunk: mc_data::math::ChunkPos) {
        let going: Vec<(BlockPos, PotentSulfur, String)> = self
            .potent_sulfurs
            .iter()
            .filter(|(p, _)| mc_data::math::ChunkPos::new(p.x >> 4, p.z >> 4) == chunk)
            .map(|(p, ps)| {
                let id = self
                    .block_entity(*p)
                    .and_then(|t| t.get_str("id").map(|s| s.to_string()))
                    .unwrap_or_else(|| self.block_state(*p).block().name().to_string());
                (*p, *ps, id)
            })
            .collect();
        for (p, ps, id) in &going {
            persist(self, *p, ps, id);
        }
        self.potent_sulfurs
            .retain(|(p, _)| mc_data::math::ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
    }
}

/// `PotentSulfurBlock.validBlockState` (`PotentSulfurBlock`) —
/// the wet-state machine: no water source above is `DRY`; below a
/// `#causes_continuous_geyser_eruptions` source cell is `CONTINUOUS`; below
/// a `#causes_periodic_geyser_eruptions` source cell the geyser states
/// `ERUPTING`/`DORMANT` cycle (entering them resets the BE countdown,
/// ); everything else is `WET`.
pub fn valid_block_state(server: &mut impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> BlockState {
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    if !is_water_source_cell(server.get_block(above)) {
        return blocks::set(state, "potent_sulfur_state", PotentSulfurState::Dry.as_str());
    }
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    let below_state = server.get_block(below);
    if below_state.block().is_in_tag("minecraft:causes_continuous_geyser_eruptions")
        && is_source_if_fluid(below_state)
    {
        return blocks::set(state, "potent_sulfur_state", PotentSulfurState::Continuous.as_str());
    }
    if below_state.block().is_in_tag("minecraft:causes_periodic_geyser_eruptions")
        && is_source_if_fluid(below_state)
    {
        let cur = sulfur_state(state);
        let is_geyser = matches!(cur, PotentSulfurState::Erupting | PotentSulfurState::Dormant);
        if !is_geyser {
            // `level.getBlockEntity(pos) instanceof PotentSulfurBlockEntity`
            // + `resetCountdown()`.
            server.potent_sulfur_reset_countdown(pos);
        }
        return if cur == PotentSulfurState::Erupting {
            state
        } else {
            blocks::set(state, "potent_sulfur_state", PotentSulfurState::Dormant.as_str())
        };
    }
    blocks::set(state, "potent_sulfur_state", PotentSulfurState::Wet.as_str())
}

/// `FluidState.isSourceOfType(Fluids.WATER)` on the cell above
/// (`PotentSulfurBlock`).
fn is_water_source_cell(state: BlockState) -> bool {
    let phys = state.physics();
    phys.fluid_source && phys.fluid_type == crate::fluid::FluidKind::WATER.id()
}

/// `PotentSulfurBlock.isSourceIfFluid` (`PotentSulfurBlock`):
/// an empty fluid state or a source.
fn is_source_if_fluid(state: BlockState) -> bool {
    let phys = state.physics();
    !phys.has_fluid || phys.fluid_source
}

/// `PotentSulfurBlockEntity.isGeyserPassableBlock`: air, the
/// water block, or a cell whose collision shape is empty. The vanilla
/// `CollisionContext` only tightens fluid-height shapes the port reads from
/// the flat state table, so the context argument has no effect here; the
/// moving piston's shape is its block entity's.
pub fn is_geyser_passable_block(
    server: &impl crate::access::ShapeContext,
    pos: BlockPos,
    state: BlockState,
) -> bool {
    state.is_air()
        || state.block().name() == "minecraft:water"
        || crate::blocks::support_shape(server, pos, state).is_empty()
}

/// `PotentSulfurBlockEntity.findNoxiousGasSourceBlock`: walk
/// up to `ALLOWED_WATER_BLOCKS_ABOVE` water cells above `origin` and return
/// the first passable (or air) cell — the gas source the water column
/// vents through. A solid cell (or a non-water fluid) ends the walk with
/// no source.
pub fn find_noxious_gas_source_block(server: &impl LevelAccess, origin: BlockPos) -> Option<BlockPos> {
    let max_y = origin.y + ALLOWED_WATER_BLOCKS_ABOVE + 1;
    let mut pos = BlockPos::new(origin.x, origin.y + 1, origin.z);
    while pos.y <= max_y {
        let state = server.get_block(pos);
        let is_water_logged = is_water_source_cell(state);
        // `!isWaterLogged || (!state.is(Blocks.WATER) && !passable)`
        if !is_water_logged
            || (state.block().name() != "minecraft:water" && !is_geyser_passable_block(server, pos, state))
        {
            // `state.isAir() || passable` → the source cell.
            return if state.is_air() || is_geyser_passable_block(server, pos, state) {
                Some(pos)
            } else {
                None
            };
        }
        pos = BlockPos::new(pos.x, pos.y + 1, pos.z);
    }
    None
}

/// `PotentSulfurBlockEntity.getUnobstructedBlockCount`: the
/// geyser force height `6 * waterBlocks` cut short at the first
/// non-passable cell above `pos`.
pub fn get_unobstructed_block_count(server: &impl LevelAccess, pos: BlockPos, water_blocks: i32) -> i32 {
    let geyser_force_height = 6 * water_blocks;
    for i in 0..geyser_force_height {
        let current = BlockPos::new(pos.x, pos.y + i, pos.z);
        if !is_geyser_passable_block(server, current, server.get_block(current)) {
            return i;
        }
    }
    geyser_force_height
}

/// `PotentSulfurBlockEntity.canBeReachedByNoxiousGas`: the eye
/// cell is passable, within `EFFECT_RANGE` of the source centre, over
/// water, and the water-to-eye segment is not blocked
/// (`haveLineOfSight`).
pub fn can_be_reached_by_noxious_gas(server: &impl LevelAccess, source_block: BlockPos, pos: Vec3) -> bool {
    let block_pos = BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32);
    if !is_geyser_passable_block(server, block_pos, server.get_block(block_pos)) {
        return false;
    }
    let center = source_center(source_block);
    let (dx, dy, dz) = (pos.x - center.x, pos.y - center.y, pos.z - center.z);
    if dx * dx + dy * dy + dz * dz > EFFECT_RANGE * EFFECT_RANGE {
        return false;
    }
    let below_source = source_center(BlockPos::new(source_block.x, source_block.y - 1, source_block.z));
    let below_pos = Vec3::new(pos.x, pos.y - 1.0, pos.z);
    is_water_cell(server, below_pos) && have_line_of_sight(server, below_source, below_pos)
}

/// `Vec3.atCenterOf(pos)`.
fn source_center(pos: BlockPos) -> Vec3 {
    Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5)
}

/// `PotentSulfurBlockEntity.isWater`: a water source cell.
fn is_water_cell(server: &impl LevelAccess, pos: Vec3) -> bool {
    let pos = BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32);
    is_water_source_cell(server.get_block(pos))
}

/// `PotentSulfurBlockEntity.haveLineOfSight` —
/// `level.clip(COLLIDER, Fluid.NONE)` must miss every block.
fn have_line_of_sight(server: &impl LevelAccess, a: Vec3, b: Vec3) -> bool {
    let getter = FnGetter(|p: BlockPos| server.get_block(p));
    clip::clip_blocks(a, b, &getter, ShapeMode::Collider, FluidMode::None).is_none()
}

/// `PotentSulfurBlockEntity.geyserPositional`:
/// `new XoroshiroRandomSource(level.getSeed() ^ GEYSER_SALT)
/// .forkPositional().at(pos)`.
pub fn geyser_positional(level_seed: i64, pos: BlockPos) -> mc_random::RandomSource {
    mc_random::RandomSource::xoroshiro(level_seed ^ GEYSER_SALT)
        .fork_positional()
        .at(pos.x, pos.y, pos.z)
}

/// `RandomSource.nextIntBetweenInclusive(min, max)`
/// (`RandomSource` — `this.nextInt(maxInclusive - minInclusive + 1)
/// + minInclusive`).
pub fn next_int_between_inclusive(rng: &mut mc_random::RandomSource, min: i32, max: i32) -> i32 {
    rng.next_int_bound(max - min + 1) + min
}

/// `SERVER_WAITING_COUNTDOWN_TICKER`'s recompute arm
/// (`PotentSulfurBlockEntity`): `DORMANT` waits
/// `10 * (waterBlocks - 1) + rand(15..=30)` ticks to erupt; `ERUPTING`
/// burns one `nextInt()` draw and waits `waterBlocks - 1 + rand(1..=2)` to
/// go dormant.
pub fn next_waiting_countdown(state: PotentSulfurState, water_blocks: i32, rng: &mut mc_random::RandomSource) -> i32 {
    if state == PotentSulfurState::Dormant {
        10 * (water_blocks - 1) + next_int_between_inclusive(rng, 15, 30)
    } else {
        rng.next_int();
        water_blocks - 1 + next_int_between_inclusive(rng, 1, 2)
    }
}

/// `PotentSulfurBlock.onPlace` (`PotentSulfurBlock`): a write
/// landing in `ERUPTING` or `CONTINUOUS` queues the block event
/// (`level.blockEvent(pos, this, 0, 0)`) whose `triggerEvent`
///  stamps `eruptionTick = gameTime`, plays the start sound
///  and fires `gameEvent(BLOCK_ACTIVATE)`.
pub fn on_place(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let st = sulfur_state(state);
    let continuous = st == PotentSulfurState::Continuous;
    if !continuous && st != PotentSulfurState::Erupting {
        return;
    }
    // `triggerEvent` runs from the queued block event; the
    // queue drains in the same game tick, so the stamp is the tick's time.
    let game_time = server.world_ticks().game_time();
    if let Some(ps) = server.world_mut().potent_sulfur_mut(pos) {
        ps.eruption_tick = game_time;
    }
    server.broadcast_block_event_at(pos, 0, 0, state.block());
    let sound = if continuous {
        "minecraft:block.potent_sulfur.geyser_continuous_eruption"
    } else {
        "minecraft:block.potent_sulfur.geyser_eruption"
    };
    server.broadcast_sound_at(pos, sound, 1.0, 1.0);
    // `level.gameEvent(BLOCK_ACTIVATE, pos, Context.of(state))`
    // (`PotentSulfurBlock`).
    server.game_event_at(
        crate::game_event::GameEvent::BLOCK_ACTIVATE,
        pos,
        crate::game_event::GameEventCtx::of_state(Some(state)),
    );
}

/// The blocks the port writes when the countdown reaches zero
/// : the geyser state flips `DORMANT ⇄ ERUPTING`.
pub fn state_after_countdown(state: PotentSulfurState) -> PotentSulfurState {
    if state == PotentSulfurState::Dormant {
        PotentSulfurState::Erupting
    } else {
        PotentSulfurState::Dormant
    }
}

/// Is this cell one of the water cells that make up the geyser column?
/// (`waterBlocks = sourceBlock.getY() - pos.getY() - 1`,.)
pub fn water_blocks_between(pos: BlockPos, source: BlockPos) -> i32 {
    source.y - pos.y - 1
}

/// `PotentSulfurBlockEntity.LAUNCH_ENTITY_TICKER`'s speed gate
/// : `entityVelocity.y < GEYSER_BASE_LAUNCH_SPEED +
/// waterBlocks * 0.1`.
pub fn launch_speed_cap(water_blocks: i32) -> f64 {
    GEYSER_BASE_LAUNCH_SPEED + water_blocks as f64 * 0.1
}

/// The block names whose default state carries the geyser `state` property.
pub fn is_potent_sulfur(name: &str) -> bool {
    name == "minecraft:potent_sulfur"
}

/// The default `DRY` state (`PotentSulfurBlock`).
pub fn default_dry_state() -> BlockState {
    Block::from_name("minecraft:potent_sulfur")
        .expect("potent_sulfur registered")
        .default_state()
}
