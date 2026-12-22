//! SculkSpreader — port of `SculkSpreader`
//! (26.2): the charge-cursor engine that spreads sculk from a catalyst or a
//! worldgen source, plus the `SculkBehaviour` contract its cursors call
//! (`SculkBehaviour`) and the `DEFAULT` behaviour.
//!
//! Cursor mechanics, all bit-exact to the reference source:
//! - `addCursors` splits a charge into cursors of at most `MAX_CHARGE`
//!   (`SculkSpreader`), capped at `MAX_CURSORS`.
//! - `updateCursors` skips cursors further than
//!   `MAX_CURSOR_DISTANCE` (chessboard), updates the rest, merges
//!   two cursors that land on the same cell when their combined charge fits
//!   (`mergeWith`), and emits the `3006` charge particle levels.
//! - `ChargeCursor.update` is the per-cursor state machine:
//!   spread a vein, use charge through the block's behaviour, then either
//!   discharge in place or hop to a random sculk-behaviour neighbour
//!   (`getValidMovementPos`) with the unobstructed-movement rule
//!   (`isMovementUnobstructed`).
//! - `Util.shuffledCopy` (`Util`) orders the 18 non-corner
//!   neighbours with `for i = n..2: swap(i-1, nextInt(i))`.
//!
//! Not in this module (the next slice): the block behaviours that override
//! `SculkBehaviour` — `SculkBlock` (charge deposit), `SculkVeinBlock`
//! (`attemptSpreadVein` via `MultifaceSpreader`), `SculkCatalystBlock`
//! (`attemptUseCharge` → shriek/sculk placement) and `SculkShriekerBlock`
//! (`attemptUseCharge` → shriek placement). Until those land every block
//! resolves to `DEFAULT`, so a cursor never leaves its seed cell.

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};

use crate::access::LevelAccess;
use crate::update::flags;
use mc_data::block::Block;

/// The random draws the cursor makes (`RandomSource.nextInt(bound)`).
pub trait RandomCursorSource {
    fn next_int_bound(&mut self, bound: i32) -> i32;
}

/// The level's stream (`ServerLevel.getRandom()` → `world_ticks.random`).
impl RandomCursorSource for mc_random::LegacyRandomSource {
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        mc_random::LegacyRandomSource::next_int_bound(self, bound)
    }
}

/// `SculkSpreader.MAX_CHARGE`.
pub const MAX_CHARGE: i32 = 1000;
/// `SculkSpreader.MAX_CURSORS`.
pub const MAX_CURSORS: usize = 32;
/// `SculkSpreader.MAX_CURSOR_DISTANCE`.
pub const MAX_CURSOR_DISTANCE: i32 = 1024;
/// `level.levelEvent(3006, …)` — the sculk charge particle event
/// (`SculkSpreader`).
pub const SCULK_CHARGE_EVENT: i32 = 3006;

/// The `SculkSpreader` configuration (`createLevelSpreader`,
/// `createWorldGenSpreader`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpreaderConfig {
    /// `isWorldGeneration`.
    pub is_world_generation: bool,
    /// `replaceableBlocks` tag.
    pub replaceable_tag: &'static str,
    /// `growthSpawnCost`.
    pub growth_spawn_cost: i32,
    /// `noGrowthRadius`.
    pub no_growth_radius: i32,
    /// `chargeDecayRate`.
    pub charge_decay_rate: i32,
    /// `additionalDecayRate`.
    pub additional_decay_rate: i32,
}

impl SpreaderConfig {
    /// `SculkSpreader.createLevelSpreader`.
    pub const LEVEL: SpreaderConfig = SpreaderConfig {
        is_world_generation: false,
        replaceable_tag: "minecraft:sculk_replaceable",
        growth_spawn_cost: 10,
        no_growth_radius: 4,
        charge_decay_rate: 10,
        additional_decay_rate: 5,
    };
    /// `SculkSpreader.createWorldGenSpreader`.
    pub const WORLDGEN: SpreaderConfig = SpreaderConfig {
        is_world_generation: true,
        replaceable_tag: "minecraft:sculk_replaceable_world_gen",
        growth_spawn_cost: 50,
        no_growth_radius: 1,
        charge_decay_rate: 5,
        additional_decay_rate: 10,
    };
}

/// `Direction` ordinal order (`DOWN, UP, NORTH, SOUTH, WEST, EAST`) — the
/// `EnumSet<Direction>` facing sets are bitmasks over it.
pub const DIRECTIONS: [(&str, i32, i32, i32); 6] = [
    ("down", 0, -1, 0),
    ("up", 0, 1, 0),
    ("north", 0, 0, -1),
    ("south", 0, 0, 1),
    ("west", -1, 0, 0),
    ("east", 1, 0, 0),
];

/// `SculkSpreader.ChargeCursor.NON_CORNER_NEIGHBOURS`:
/// `BlockPos.betweenClosedStream((-1,-1,-1),(1,1,1))` filtered to face and
/// edge neighbours (x fastest, then y, then z — `BlockPos`),
/// origin excluded: 18 offsets.
pub fn non_corner_neighbours() -> [(i32, i32, i32); 18] {
    let mut out = [(0, 0, 0); 18];
    let mut n = 0;
    for z in -1..=1 {
        for y in -1..=1 {
            for x in -1..=1 {
                if (x == 0 || y == 0 || z == 0) && !(x == 0 && y == 0 && z == 0) {
                    out[n] = (x, y, z);
                    n += 1;
                }
            }
        }
    }
    debug_assert_eq!(n, 18);
    out
}

/// `Util.shuffledCopy(list, random)` (`Util`): the Fisher–Yates
/// variant `for i = n..2: swap(i-1, nextInt(i))`.
pub fn shuffled_copy<T: Copy, R: RandomCursorSource + ?Sized>(input: &[T], random: &mut R) -> Vec<T> {
    let mut list = input.to_vec();
    let mut i = list.len();
    while i > 1 {
        let swap_to = random.next_int_bound(i as i32) as usize;
        list.swap(i - 1, swap_to);
        i -= 1;
    }
    list
}

/// `MultifaceBlock.availableFaces` (`MultifaceBlock`): the faces
/// whose boolean property is set on the state, as a bitmask over
/// [`DIRECTIONS`]. Non-multiface blocks have none.
pub fn available_faces(state: BlockState) -> u8 {
    let mut faces = 0u8;
    for (i, (name, _, _, _)) in DIRECTIONS.iter().enumerate() {
        if state.property(name) == Some("true") {
            faces |= 1 << i;
        }
    }
    faces
}

/// `SculkSpreader.ChargeCursor`: one charge carrier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChargeCursor {
    /// `pos` — the cell the cursor sits on.
    pub pos: BlockPos,
    /// `charge` (`0..=1000`).
    pub charge: i32,
    /// `updateDelay` — ticks before the next update.
    pub update_delay: i32,
    /// `decayDelay` (`1` on creation: `ChargeCursor(pos, charge)`).
    pub decay_delay: i32,
    /// `facings` — the faces the cursor's last cell exposed, bitmask.
    pub facings: Option<u8>,
}

impl ChargeCursor {
    /// `ChargeCursor(BlockPos, int)`.
    pub fn new(pos: BlockPos, charge: i32) -> Self {
        Self { pos, charge, update_delay: 0, decay_delay: 1, facings: None }
    }

    /// `isPosUnreasonable`: chessboard distance above the cap.
    pub fn is_pos_unreasonable(&self, origin: BlockPos) -> bool {
        chess_dist(self.pos, origin) > MAX_CURSOR_DISTANCE
    }

    /// `mergeWith`: the other cursor's charge moves here and its
    /// delay is the minimum of the two.
    pub fn merge_with(&mut self, other: &mut ChargeCursor) {
        self.charge += other.charge;
        other.charge = 0;
        self.update_delay = self.update_delay.min(other.update_delay);
    }
}

/// `BlockPos.distChessboard` — `max(|dx|, |dy|, |dz|)`.
pub fn chess_dist(a: BlockPos, b: BlockPos) -> i32 {
    (a.x - b.x).abs().max((a.y - b.y).abs()).max((a.z - b.z).abs())
}

/// `BlockPos.distManhattan`.
pub fn manhattan_dist(a: BlockPos, b: BlockPos) -> i32 {
    (a.x - b.x).abs() + (a.y - b.y).abs() + (a.z - b.z).abs()
}

/// `SculkSpreader.addCursors`: split `charge` into cursors of at
/// most [`MAX_CHARGE`] each.
pub fn add_cursors(cursors: &mut Vec<ChargeCursor>, start: BlockPos, mut charge: i32) {
    while charge > 0 {
        let current = charge.min(MAX_CHARGE);
        add_cursor(cursors, ChargeCursor::new(start, current));
        charge -= current;
    }
}

/// `SculkSpreader.addCursor`: dropped once [`MAX_CURSORS`] is reached.
fn add_cursor(cursors: &mut Vec<ChargeCursor>, cursor: ChargeCursor) {
    if cursors.len() < MAX_CURSORS {
        cursors.push(cursor);
    }
}

/// `SculkSpreader.ChargeCursor.shouldUpdate`: positive charge,
/// and either world generation or a chunk that ticks.
fn should_update<A: LevelAccess>(access: &A, cursor: &ChargeCursor, origin: BlockPos, is_world_gen: bool) -> bool {
    if cursor.charge <= 0 {
        return false;
    }
    if is_world_gen {
        return true;
    }
    // `serverLevel.shouldTickBlocksAt(originPos)` —
    // `DistanceManager.inBlockTickingRange`, i.e. the chunk is inside some
    // simulation ticket's block-ticking range (`crate::ticks
    // ::chunk_is_block_ticking`).
    let cp = ChunkPos::new(origin.x >> 4, origin.z >> 4);
    crate::ticks::chunk_is_block_ticking(access, cp)
}

/// The per-block behaviour the cursor calls (`SculkBehaviour`,
/// `SculkBehaviour`). Only [`DEFAULT`] exists in this slice.
pub trait SculkBehaviour {
    /// `getSculkSpreadDelay`.
    fn sculk_spread_delay(&self) -> i32 {
        1
    }
    /// `updateDecayDelay` (the interface default is 1).
    fn update_decay_delay(&self, age: i32) -> i32 {
        let _ = age;
        1
    }
    /// `canChangeBlockStateOnSpread`.
    fn can_change_block_state_on_spread(&self) -> bool {
        true
    }
    /// `attemptSpreadVein`. The multiface spreader's `spreadAll`
    /// (`MultifaceSpreader`) is not ported, so the default reports
    /// no spread.
    fn attempt_spread_vein<A: LevelAccess>(
        &self,
        _access: &mut A,
        _pos: BlockPos,
        _state: BlockState,
        _facings: Option<u8>,
        _post_process: bool,
    ) -> bool {
        false
    }
    /// `onDischarged` — the default is a no-op.
    fn on_discharged<A: LevelAccess>(
        &self,
        _access: &mut A,
        _state: BlockState,
        _pos: BlockPos,
        _random: &mut dyn RandomCursorSource,
    ) {
    }
    /// `attemptUseCharge` (abstract).
    fn attempt_use_charge<A: LevelAccess>(
        &self,
        cursor: &ChargeCursor,
        access: &mut A,
        origin: BlockPos,
        random: &mut dyn RandomCursorSource,
        cfg: SpreaderConfig,
        spread_veins: bool,
    ) -> i32;
}


/// `SculkVeinBlock.hasSubstrateAccess` (`SculkVeinBlock`): a
/// sculk vein with a face whose neighbour is `#sculk_replaceable`.
pub fn has_substrate_access<A: LevelAccess>(access: &A, state: BlockState, pos: BlockPos, replaceable_tag: &str) -> bool {
    if state.block().name() != "minecraft:sculk_vein" {
        return false;
    }
    let faces = available_faces(state);
    for (i, (_, dx, dy, dz)) in DIRECTIONS.iter().enumerate() {
        if faces & (1 << i) != 0
            && access
                .get_block(BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz))
                .is_in_tag(replaceable_tag)
        {
            return true;
        }
    }
    false
}

/// `SculkSpreader.getValidMovementPos`: walk the shuffled
/// non-corner neighbours; a sculk-behaviour neighbour with an unobstructed
/// step is a candidate, and one with substrate access ends the walk.
pub fn get_valid_movement_pos<A: LevelAccess, R: RandomCursorSource + ?Sized>(
    access: &A,
    pos: BlockPos,
    random: &mut R,
    replaceable_tag: &str,
) -> Option<BlockPos> {
    let mut sculk_pos = pos;
    for (dx, dy, dz) in shuffled_copy(&non_corner_neighbours(), random) {
        let neighbour = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
        let transferee = access.get_block(neighbour);
        if is_sculk_behaviour(transferee)
            && is_movement_unobstructed(pos, neighbour, |p, d| crate::blocks::sturdy(access, p, d))
        {
            sculk_pos = neighbour;
            if has_substrate_access(access, transferee, neighbour, replaceable_tag) {
                break;
            }
        }
    }
    if sculk_pos == pos {
        None
    } else {
        Some(sculk_pos)
    }
}

impl ChargeCursor {
    /// `ChargeCursor.update`: one tick of the cursor state
    /// machine over the block at `pos`.
    pub fn update<A: LevelAccess, R: RandomCursorSource>(
        &mut self,
        access: &mut A,
        origin: BlockPos,
        random: &mut R,
        cfg: SpreaderConfig,
        spread_veins: bool,
    ) {
        if !should_update(access, self, origin, cfg.is_world_generation) {
            return;
        }
        if self.update_delay > 0 {
            self.update_delay -= 1;
            return;
        }
        let mut current = access.get_block(self.pos);
        let mut behaviour = behaviour_of(current);
        if spread_veins && behaviour.attempt_spread_vein(access, self.pos, current, self.facings, cfg.is_world_generation) {
            // `if (canChangeBlockStateOnSpread()) re-read the state`.
            if behaviour.can_change_block_state_on_spread() {
                current = access.get_block(self.pos);
                behaviour = behaviour_of(current);
            }
            // `playSound(null, pos, SCULK_BLOCK_SPREAD, BLOCKS, 1, 1)`.
            access.broadcast_sound_at(self.pos, "minecraft:block.sculk.spread", 1.0, 1.0);
        }
        self.charge = behaviour.attempt_use_charge(self, access, origin, random, cfg, spread_veins);
        if self.charge <= 0 {
            behaviour.on_discharged(access, current, self.pos, random);
            return;
        }
        if let Some(transfer) = get_valid_movement_pos(&*access, self.pos, random, cfg.replaceable_tag) {
            behaviour.on_discharged(access, current, self.pos, random);
            self.pos = transfer;
            // Worldgen cursors stay within 15 blocks horizontally of the
            // origin: `closerThan(Vec3i(origin.x, pos.y, origin.z), 15.0)`
            //  is a strict `distSqr < 225`.
            if cfg.is_world_generation {
                let (dx, dz) = ((transfer.x - origin.x) as f64, (transfer.z - origin.z) as f64);
                if dx * dx + dz * dz >= 225.0 {
                    self.charge = 0;
                    return;
                }
            }
            current = access.get_block(transfer);
        }
        if is_sculk_behaviour(current) {
            self.facings = Some(available_faces(current));
        }
        self.decay_delay = behaviour.update_decay_delay(self.decay_delay);
        self.update_delay = behaviour.sculk_spread_delay();
    }
}

/// `SculkSpreader.updateCursors`: update every in-range cursor,
/// merge cursors that meet on one cell when the sum fits [`MAX_CHARGE`]
/// (non-worldgen only), drop the spent ones (`levelEvent 3006`), and emit the
/// per-cell charge particles. `chargeMap` is kept in insertion order, where
/// vanilla's `Object2IntOpenHashMap` is hash-ordered — only the emission
/// order of the client particle events differs.
pub fn update_cursors<A: LevelAccess, R: RandomCursorSource>(
    cursors: &mut Vec<ChargeCursor>,
    access: &mut A,
    origin: BlockPos,
    random: &mut R,
    cfg: SpreaderConfig,
    spread_veins: bool,
) {
    if cursors.is_empty() {
        return;
    }
    let mut processed: Vec<ChargeCursor> = Vec::new();
    let mut mergeable: Vec<(BlockPos, usize)> = Vec::new();
    let mut charge_map: Vec<(BlockPos, i32)> = Vec::new();
    for mut cursor in cursors.drain(..) {
        if cursor.is_pos_unreasonable(origin) {
            continue;
        }
        cursor.update(access, origin, random, cfg, spread_veins);
        if cursor.charge <= 0 {
            access.broadcast_level_event_at(SCULK_CHARGE_EVENT, cursor.pos, 0);
            continue;
        }
        let pos = cursor.pos;
        match charge_map.iter_mut().find(|(p, _)| *p == pos) {
            Some((_, c)) => *c += cursor.charge,
            None => charge_map.push((pos, cursor.charge)),
        }
        match mergeable.iter().position(|(p, _)| *p == pos) {
            None => {
                mergeable.push((pos, processed.len()));
                processed.push(cursor);
            }
            Some(slot) => {
                let idx = mergeable[slot].1;
                if !cfg.is_world_generation && cursor.charge + processed[idx].charge <= MAX_CHARGE {
                    let mut moved = cursor;
                    processed[idx].merge_with(&mut moved);
                } else {
                    processed.push(cursor);
                    if cursor.charge < processed[idx].charge {
                        mergeable[slot].1 = processed.len() - 1;
                    }
                }
            }
        }
    }
    for (pos, charge) in charge_map {
        let Some((_, idx)) = mergeable.iter().find(|(p, _)| *p == pos) else {
            continue;
        };
        let Some(faces) = processed[*idx].facings else {
            continue;
        };
        if charge > 0 {
            // `numParticles = (int)(Math.log1p(charge) / 2.3) + 1`.
            let num_particles = ((charge as f64).ln_1p() / 2.299999952316284) as i32 + 1;
            // `data = (numParticles << 6) + MultifaceBlock.pack(faces)`.
            let data = (num_particles << 6) + faces as i32;
            access.broadcast_level_event_at(SCULK_CHARGE_EVENT, pos, data);
        }
    }
    *cursors = processed;
}

/// `SculkSpreader.ChargeCursor.isMovementUnobstructed`: an
/// axis-aligned step is always unobstructed; a diagonal needs one of its two
/// component faces open (`isUnobstructed`).
pub fn is_movement_unobstructed(
    from: BlockPos,
    to: BlockPos,
    face_sturdy: impl Fn(BlockPos, u8) -> bool,
) -> bool {
    if manhattan_dist(from, to) == 1 {
        return true;
    }
    let (dx, dy, dz) = (to.x - from.x, to.y - from.y, to.z - from.z);
    // `isUnobstructed`: the test cell is `from.relative(dir)`,
    // queried for the face pointing back at `from` (`dir.getOpposite()`,
    // which is `dir ^ 1` in the [`DIRECTIONS`] order).
    let open = |dir: u8| {
        let (_, ox, oy, oz) = DIRECTIONS[dir as usize];
        let test = BlockPos::new(from.x + ox, from.y + oy, from.z + oz);
        !face_sturdy(test, dir ^ 1)
    };
    let dir_x = if dx < 0 { 4u8 } else { 5u8 };
    let dir_y = if dy < 0 { 0u8 } else { 1u8 };
    let dir_z = if dz < 0 { 2u8 } else { 3u8 };
    if dx == 0 {
        open(dir_y) || open(dir_z)
    } else if dy == 0 {
        open(dir_x) || open(dir_z)
    } else {
        open(dir_x) || open(dir_y)
    }
}

/// The three behaviour classes the cursor dispatches to
/// (`SculkSpreader.getBlockBehaviour`): `DEFAULT`, `SculkBlock`
/// (`sculk`) and `SculkVeinBlock` (`sculk_vein`). The catalyst and shrieker
/// behaviours are not in this slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Behaviour {
    Default,
    Sculk,
    Vein,
}

/// `SculkSpreader.getBlockBehaviour`.
pub fn behaviour_of(state: BlockState) -> Behaviour {
    match state.block().name() {
        "minecraft:sculk" => Behaviour::Sculk,
        "minecraft:sculk_vein" => Behaviour::Vein,
        _ => Behaviour::Default,
    }
}

/// `state.getBlock() instanceof SculkBehaviour` (`SculkSpreader`,
/// ): the sculk block and the vein are the sculk-family blocks
/// ported so far.
pub fn is_sculk_behaviour(state: BlockState) -> bool {
    behaviour_of(state) != Behaviour::Default
}

impl SculkBehaviour for Behaviour {
    fn update_decay_delay(&self, age: i32) -> i32 {
        match self {
            // `DEFAULT.updateDecayDelay` (`SculkBehaviour`).
            Behaviour::Default => (age - 1).max(0),
            // The interface default (`SculkBehaviour`).
            _ => 1,
        }
    }

    /// `SculkBlock.canChangeBlockStateOnSpread` (`SculkBlock`) is
    /// false; the vein keeps the interface default true.
    fn can_change_block_state_on_spread(&self) -> bool {
        !matches!(self, Behaviour::Sculk)
    }

    /// `attemptSpreadVein` (`SculkBehaviour`, `SculkVeinBlock`,
    /// `DEFAULT`). `DEFAULT` (`SculkBehaviour`) branches on the
    /// cursor's facings: `null` runs the same-space spreader, a non-empty set
    /// regrows veins on air/water, an empty set takes the interface default.
    /// `SculkBlock` and the vein take the interface default: the vein's
    /// `spreadAll` over the block's own state (`canSpreadFrom` is true for
    /// any block that is not a vein, `SculkVeinBlock`).
    fn attempt_spread_vein<A: LevelAccess>(
        &self,
        access: &mut A,
        pos: BlockPos,
        state: BlockState,
        facings: Option<u8>,
        post_process: bool,
    ) -> bool {
        match self {
            Behaviour::Default => match facings {
                None => spread_all(access, &SAME_POSITION_ORDER, state, pos, post_process) > 0,
                Some(f) if f != 0 => {
                    if !state.is_air() && state.block().name() != "minecraft:water" {
                        false
                    } else {
                        regrow(access, pos, state, f)
                    }
                }
                Some(_) => spread_all(access, &DEFAULT_SPREAD_ORDER, state, pos, post_process) > 0,
            },
            Behaviour::Sculk | Behaviour::Vein => {
                spread_all(access, &DEFAULT_SPREAD_ORDER, state, pos, post_process) > 0
            }
        }
    }

    fn on_discharged<A: LevelAccess>(
        &self,
        access: &mut A,
        state: BlockState,
        pos: BlockPos,
        _random: &mut dyn RandomCursorSource,
    ) {
        if let Behaviour::Vein = self {
            vein_on_discharged(access, state, pos);
        }
    }

    fn attempt_use_charge<A: LevelAccess>(
        &self,
        cursor: &ChargeCursor,
        access: &mut A,
        origin: BlockPos,
        random: &mut dyn RandomCursorSource,
        cfg: SpreaderConfig,
        spread_veins: bool,
    ) -> i32 {
        match self {
            Behaviour::Default => {
                if cursor.decay_delay > 0 {
                    cursor.charge
                } else {
                    0
                }
            }
            Behaviour::Sculk => sculk_attempt_use_charge(cursor, access, origin, random, cfg),
            Behaviour::Vein => vein_attempt_use_charge(cursor, access, random, cfg, spread_veins),
        }
    }
}

/// `SculkBlock.attemptUseCharge` (`SculkBlock`).
fn sculk_attempt_use_charge<A: LevelAccess>(
    cursor: &ChargeCursor,
    access: &mut A,
    origin: BlockPos,
    random: &mut dyn RandomCursorSource,
    cfg: SpreaderConfig,
) -> i32 {
    let charge = cursor.charge;
    if charge == 0 || random.next_int_bound(cfg.charge_decay_rate) != 0 {
        return charge;
    }
    let charge_pos = cursor.pos;
    // `chargePos.closerThan(originPos, noGrowthRadius)`: squared
    // 3D distance strictly below the radius squared.
    let is_close = dist_sqr_i64(charge_pos, origin) < (cfg.no_growth_radius as i64).pow(2);
    if !is_close && can_place_growth(access, charge_pos) {
        let cost = cfg.growth_spawn_cost;
        if random.next_int_bound(cost) < charge {
            let growth_pos = BlockPos::new(charge_pos.x, charge_pos.y + 1, charge_pos.z);
            let growth = random_growth_state(access, growth_pos, random, cfg.is_world_generation);
            let _ = access.set_block(growth_pos, growth, flags::UPDATE_ALL);
            let sound = if growth.block().name() == "minecraft:sculk_shrieker" {
                "minecraft:block.sculk_shrieker.place"
            } else {
                "minecraft:block.sculk_sensor.place"
            };
            access.broadcast_sound_at(charge_pos, sound, 1.0, 1.0);
        }
        return (charge - cost).max(0);
    }
    if random.next_int_bound(cfg.additional_decay_rate) != 0 {
        charge
    } else {
        let penalty = if is_close {
            1
        } else {
            decay_penalty(cfg, charge_pos, origin, charge)
        };
        charge - penalty
    }
}

/// `SculkBlock.getDecayPenalty` (`SculkBlock`) — float arithmetic
/// as in the source: `Mth.square((float)sqrt(distSqr) - r)` over
/// `Mth.square(24 - r)`, clamped to `[0, 1]`, then `max(1, (int)(charge * f * 0.5F))`.
pub fn decay_penalty(cfg: SpreaderConfig, pos: BlockPos, origin: BlockPos, charge: i32) -> i32 {
    let r = cfg.no_growth_radius;
    let dist = (dist_sqr_i64(pos, origin) as f64).sqrt() as f32;
    let inner = dist - r as f32;
    let outer_sq = inner * inner;
    let max_reach_sq = ((24 - r) * (24 - r)) as f32;
    let factor = (outer_sq / max_reach_sq).min(1.0f32);
    ((charge as f32 * factor * 0.5f32) as i32).max(1)
}

/// `SculkBlock.canPlaceGrowth` (`SculkBlock`): the cell above is
/// air or water, and at most two sensors/shriekers sit in the 9x3x9 box.
fn can_place_growth<A: LevelAccess>(access: &A, pos: BlockPos) -> bool {
    let above = access.get_block(BlockPos::new(pos.x, pos.y + 1, pos.z));
    let open = above.is_air() || above.block().name() == "minecraft:water";
    if !open {
        return false;
    }
    let mut growth_count = 0;
    for y in pos.y..=pos.y + 2 {
        for z in pos.z - 4..=pos.z + 4 {
            for x in pos.x - 4..=pos.x + 4 {
                let name = access.get_block(BlockPos::new(x, y, z));
                if matches!(name.block().name(), "minecraft:sculk_sensor" | "minecraft:sculk_shrieker") {
                    growth_count += 1;
                }
                if growth_count > 2 {
                    return false;
                }
            }
        }
    }
    true
}

/// `SculkBlock.getRandomGrowthState` (`SculkBlock`): one in eleven
/// is a shrieker (`CAN_SUMMON` = worldgen), the rest sensors; waterlogged when
/// the cell holds fluid.
fn random_growth_state<A: LevelAccess>(
    access: &A,
    pos: BlockPos,
    random: &mut dyn RandomCursorSource,
    is_world_gen: bool,
) -> BlockState {
    let state = if random.next_int_bound(11) == 0 {
        let shrieker = Block::from_name("minecraft:sculk_shrieker").expect("shrieker").default_state();
        crate::blocks::set(shrieker, "can_summon", if is_world_gen { "true" } else { "false" })
    } else {
        Block::from_name("minecraft:sculk_sensor").expect("sensor").default_state()
    };
    if state.property("waterlogged").is_some() && access.get_block(pos).physics().has_fluid {
        crate::blocks::set(state, "waterlogged", "true")
    } else {
        state
    }
}

/// `SculkVeinBlock.attemptUseCharge` (`SculkVeinBlock`).
fn vein_attempt_use_charge<A: LevelAccess>(
    cursor: &ChargeCursor,
    access: &mut A,
    random: &mut dyn RandomCursorSource,
    cfg: SpreaderConfig,
    spread_veins: bool,
) -> i32 {
    if spread_veins && attempt_place_sculk(access, cursor.pos, random, cfg) {
        return cursor.charge - 1;
    }
    if random.next_int_bound(cfg.charge_decay_rate) == 0 {
        // `Mth.floor(cursor.getCharge() * 0.5F)`.
        (cursor.charge as f32 * 0.5f32).floor() as i32
    } else {
        cursor.charge
    }
}

/// `SculkVeinBlock.attemptPlaceSculk` (`SculkVeinBlock`): walk the
/// six directions in random order; a face that supports the vein and a
/// replaceable neighbour becomes sculk, the new sculk spreads its veins, and
/// the veins around that cell are discharged. `pushEntitiesUp` is not ported.
fn attempt_place_sculk<A: LevelAccess>(
    access: &mut A,
    pos: BlockPos,
    random: &mut dyn RandomCursorSource,
    cfg: SpreaderConfig,
) -> bool {
    let state = access.get_block(pos);
    let order: [u8; 6] = [0, 1, 2, 3, 4, 5];
    // `Direction.allShuffled(random)` — the shuffled ordinals (inferred to be
    // the Util shuffle over `Direction.values()`).
    for support in shuffled_copy(&order, random) {
        if available_faces(state) & (1 << support) == 0 {
            continue;
        }
        let (_, dx, dy, dz) = DIRECTIONS[support as usize];
        let support_pos = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
        if !access.get_block(support_pos).is_in_tag(cfg.replaceable_tag) {
            continue;
        }
        let sculk = Block::from_name("minecraft:sculk").expect("sculk").default_state();
        let _ = access.set_block(support_pos, sculk, flags::UPDATE_ALL);
        access.broadcast_sound_at(support_pos, "minecraft:block.sculk.spread", 1.0, 1.0);
        // `this.veinSpreader.spreadAll(defaultSculk, level, supportPos, ...)`
        // (`SculkVeinBlock`): the new sculk is a valid spread source.
        spread_all(access, &DEFAULT_SPREAD_ORDER, sculk, support_pos, cfg.is_world_generation);
        let skip = support ^ 1;
        for (i, (_, vx, vy, vz)) in DIRECTIONS.iter().enumerate() {
            if i as u8 == skip {
                continue;
            }
            let vein_pos = BlockPos::new(support_pos.x + vx, support_pos.y + vy, support_pos.z + vz);
            let possible = access.get_block(vein_pos);
            if possible.block().name() == "minecraft:sculk_vein" {
                vein_on_discharged(access, possible, vein_pos);
            }
        }
        return true;
    }
    false
}

/// `SculkVeinBlock.onDischarged` (`SculkVeinBlock`): clear the
/// faces that now touch sculk; with no face left the vein becomes air, or
/// water when the cell was waterlogged.
fn vein_on_discharged<A: LevelAccess>(access: &mut A, state: BlockState, pos: BlockPos) {
    if state.block().name() != "minecraft:sculk_vein" {
        return;
    }
    let mut faces = available_faces(state);
    for (i, (_, dx, dy, dz)) in DIRECTIONS.iter().enumerate() {
        if faces & (1 << i) == 0 {
            continue;
        }
        let neighbour = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
        if access.get_block(neighbour).block().name() == "minecraft:sculk" {
            faces &= !(1 << i);
        }
    }
    let mut next = state;
    for (i, (name, _, _, _)) in DIRECTIONS.iter().enumerate() {
        next = crate::blocks::set(next, name, if faces & (1 << i) != 0 { "true" } else { "false" });
    }
    if faces == 0 {
        next = if state.property("waterlogged") == Some("true") {
            Block::from_name("minecraft:water").expect("water").default_state()
        } else {
            BlockState::AIR
        };
    }
    let _ = access.set_block(pos, next, flags::UPDATE_ALL);
}

/// Squared 3D distance (`BlockPos.distSqr` on integer cells).
pub fn dist_sqr_i64(a: BlockPos, b: BlockPos) -> i64 {
    let (dx, dy, dz) = ((a.x - b.x) as i64, (a.y - b.y) as i64, (a.z - b.z) as i64);
    dx * dx + dy * dy + dz * dz
}

// ---- MultifaceSpreader (MultifaceSpreader, 26.2) ----

/// `MultifaceSpreader.SpreadPos` (record, `MultifaceSpreader`): a cell
/// and the face it is entered on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpreadPos {
    pub pos: BlockPos,
    pub face: u8,
}

/// `MultifaceSpreader.SpreadType` (enum, `MultifaceSpreader`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpreadType {
    SamePosition,
    SamePlane,
    WrapAround,
}

/// `MultifaceSpreader.DEFAULT_SPREAD_ORDER` (`MultifaceSpreader`).
pub const DEFAULT_SPREAD_ORDER: [SpreadType; 3] =
    [SpreadType::SamePosition, SpreadType::SamePlane, SpreadType::WrapAround];
/// `SculkVeinBlock.sameSpaceSpreader`'s order (`SculkVeinBlock`).
pub const SAME_POSITION_ORDER: [SpreadType; 1] = [SpreadType::SamePosition];

/// `Direction.relative` on a [`DIRECTIONS`] ordinal.
pub fn step(pos: BlockPos, dir: u8) -> BlockPos {
    let (_, x, y, z) = DIRECTIONS[dir as usize];
    BlockPos::new(pos.x + x, pos.y + y, pos.z + z)
}

impl SpreadType {
    /// `SpreadType.getSpreadPos` (enum bodies): SAME_POSITION `(pos, spreadDir)`;
    /// SAME_PLANE `(pos.relative(spreadDir), fromFace)`; WRAP_AROUND
    /// `(pos.relative(spreadDir).relative(fromFace), spreadDir.opposite)`.
    pub fn spread_pos(self, pos: BlockPos, spread_dir: u8, from_face: u8) -> SpreadPos {
        match self {
            SpreadType::SamePosition => SpreadPos { pos, face: spread_dir },
            SpreadType::SamePlane => SpreadPos { pos: step(pos, spread_dir), face: from_face },
            SpreadType::WrapAround => SpreadPos {
                pos: step(step(pos, spread_dir), from_face),
                face: spread_dir ^ 1,
            },
        }
    }
}

/// `MultifaceBlock.hasFace` (`MultifaceBlock`).
fn has_face(state: BlockState, face: u8) -> bool {
    available_faces(state) & (1 << face) != 0
}

/// `SculkVeinSpreaderConfig.isOtherBlockValidAsSource` (`SculkVeinBlock:
/// 133-135`): anything but a vein can source a spread.
fn is_other_block_valid_as_source(state: BlockState) -> bool {
    state.block().name() != "minecraft:sculk_vein"
}

/// `SpreadConfig.canSpreadFrom` (`MultifaceSpreader`, default method).
fn can_spread_from(state: BlockState, face: u8) -> bool {
    is_other_block_valid_as_source(state) || has_face(state, face)
}

/// `MultifaceBlock.canAttachTo` (`MultifaceBlock`): the
/// neighbour's face toward us is full. The port's `is_face_sturdy` is the
/// full-support face test (`physics().sturdy_faces`); the support and
/// collision shapes are not separated.
fn can_attach_to<A: LevelAccess>(access: &A, dir: u8, neighbour: BlockPos) -> bool {
    crate::blocks::sturdy(access, neighbour, dir ^ 1)
}

/// `MultifaceBlock.updateShape` (MultifaceBlock), the glow lichen
/// and sculk vein shape: a waterlogged vein retick its water, a face whose
/// neighbour no longer `canAttachTo` is removed, and a state left without
/// faces becomes air (`removeFace`, MultifaceBlock). The
/// neighbour state is read through `access` so a moving piston answers with
/// its block-entity shape; the parameter stays as vanilla passes it.
pub fn multiface_shape<A: crate::access::ShapeContext>(
    access: &mut A,
    pos: BlockPos,
    state: BlockState,
    dir: u8,
    _neighbour_state: BlockState,
) -> BlockState {
    if state.property("waterlogged") == Some("true") {
        let delay = crate::fluid::tick_delay(access.dimension_spec(), crate::fluid::FluidKind::WATER);
        access.schedule_fluid_tick(pos, crate::fluid::FluidKind::WATER, delay);
    }
    if available_faces(state) & (1 << dir) == 0 || crate::multiface::can_attach_to(access, step(pos, dir), dir) {
        return if available_faces(state) == 0 { BlockState::AIR } else { state };
    }
    let (name, _, _, _) = DIRECTIONS[dir as usize];
    match state.with_property(name, "false") {
        Some(removed) if available_faces(removed) != 0 => removed,
        _ => BlockState::AIR,
    }
}

/// `MultifaceBlock.isValidStateForPlacement` (`MultifaceBlock`);
/// `isFaceSupported` is true for the vein.
fn is_valid_state_for_placement<A: LevelAccess>(access: &A, old: BlockState, placement: BlockPos, dir: u8) -> bool {
    let old_is_vein = old.block().name() == "minecraft:sculk_vein";
    if old_is_vein && has_face(old, dir) {
        return false;
    }
    can_attach_to(access, dir, step(placement, dir))
}

/// `DefaultSpreaderConfig.stateCanBeReplaced` (`MultifaceSpreader`):
/// air, this block, or a water source.
fn default_state_can_be_replaced(existing: BlockState) -> bool {
    existing.is_air()
        || existing.block().name() == "minecraft:sculk_vein"
        || existing.block().name() == "minecraft:water"
}

/// `SculkVeinSpreaderConfig.stateCanBeReplaced` (`SculkVeinBlock`).
fn state_can_be_replaced<A: LevelAccess>(
    access: &A,
    source: BlockPos,
    placement: BlockPos,
    placement_dir: u8,
    existing: BlockState,
) -> bool {
    let against = access.get_block(step(placement, placement_dir)).block().name();
    if matches!(against, "minecraft:sculk" | "minecraft:sculk_catalyst" | "minecraft:moving_piston") {
        return false;
    }
    if manhattan_dist(source, placement) == 2 {
        let neighbour = step(source, placement_dir ^ 1);
        if crate::blocks::sturdy(access, neighbour, placement_dir) {
            return false;
        }
    }
    if existing.physics().has_fluid && existing.block().name() != "minecraft:water" {
        return false;
    }
    if existing.is_in_tag("minecraft:fire") {
        return false;
    }
    existing.physics().replaceable || default_state_can_be_replaced(existing)
}

/// `DefaultSpreaderConfig.canSpreadInto` (`MultifaceSpreader`): the
/// vein's `stateCanBeReplaced` and `isValidStateForPlacement`.
fn can_spread_into<A: LevelAccess>(access: &A, source: BlockPos, sp: SpreadPos) -> bool {
    let existing = access.get_block(sp.pos);
    state_can_be_replaced(access, source, sp.pos, sp.face, existing)
        && is_valid_state_for_placement(access, existing, sp.pos, sp.face)
}

/// `SpreadConfig.getStateForPlacement` → `MultifaceBlock.getStateForPlacement`
/// (`MultifaceBlock`): keep the vein, or start a new one
/// (waterlogged over water), then set the placement face.
fn state_for_placement<A: LevelAccess>(access: &A, old: BlockState, placement: BlockPos, dir: u8) -> Option<BlockState> {
    if !is_valid_state_for_placement(access, old, placement, dir) {
        return None;
    }
    let vein = Block::from_name("minecraft:sculk_vein").expect("vein").default_state();
    let base = if old.block().name() == "minecraft:sculk_vein" {
        old
    } else if old.block().name() == "minecraft:water" {
        crate::blocks::set(vein, "waterlogged", "true")
    } else {
        vein
    };
    Some(crate::blocks::set(base, DIRECTIONS[dir as usize].0, "true"))
}

/// `SpreadConfig.placeBlock` (`MultifaceSpreader`): `setBlock(pos, state, 2)`.
/// Post-processing (`markPosForPostProcessing`) is not modelled.
fn place_block<A: LevelAccess>(access: &mut A, sp: SpreadPos, old: BlockState) -> bool {
    match state_for_placement(&*access, old, sp.pos, sp.face) {
        Some(next) => access.set_block(sp.pos, next, flags::UPDATE_CLIENTS).is_some(),
        None => false,
    }
}

/// `MultifaceSpreader.getSpreadFromFaceTowardDirection` (`MultifaceSpreader`).
fn get_spread_from_face_toward_direction<A: LevelAccess>(
    access: &A,
    types: &[SpreadType],
    state: BlockState,
    source: BlockPos,
    from: u8,
    spread_dir: u8,
) -> Option<SpreadPos> {
    if spread_dir / 2 == from / 2 {
        return None;
    }
    if is_other_block_valid_as_source(state) || (has_face(state, from) && !has_face(state, spread_dir)) {
        for t in types {
            let sp = t.spread_pos(source, spread_dir, from);
            if can_spread_into(access, source, sp) {
                return Some(sp);
            }
        }
        None
    } else {
        None
    }
}

/// `MultifaceSpreader.spreadFromFaceTowardDirection` → `spreadToFace`.
fn spread_from_face_toward_direction<A: LevelAccess>(
    access: &mut A,
    types: &[SpreadType],
    state: BlockState,
    source: BlockPos,
    from: u8,
    spread_dir: u8,
) -> Option<SpreadPos> {
    let sp = get_spread_from_face_toward_direction(&*access, types, state, source, from, spread_dir)?;
    let old = access.get_block(sp.pos);
    if place_block(access, sp, old) {
        Some(sp)
    } else {
        None
    }
}

/// `MultifaceSpreader.spreadFromFaceTowardAllDirections` (`MultifaceSpreader`):
/// the count of directions that spread.
fn spread_from_face_toward_all_directions<A: LevelAccess>(
    access: &mut A,
    types: &[SpreadType],
    state: BlockState,
    source: BlockPos,
    from: u8,
) -> i64 {
    let mut count = 0;
    for dir in 0..6u8 {
        if spread_from_face_toward_direction(access, types, state, source, from, dir).is_some() {
            count += 1;
        }
    }
    count
}

/// `MultifaceSpreader.spreadAll` (`MultifaceSpreader`): every
/// spreadable face of `state` spreads toward all directions; returns the
/// number of placements.
pub fn spread_all<A: LevelAccess>(
    access: &mut A,
    types: &[SpreadType],
    state: BlockState,
    pos: BlockPos,
    post_process: bool,
) -> i64 {
    let _ = post_process;
    let mut total = 0;
    for from in 0..6u8 {
        if can_spread_from(state, from) {
            total += spread_from_face_toward_all_directions(access, types, state, pos, from);
        }
    }
    total
}

/// `SculkVeinBlock.regrow` (`SculkVeinBlock`): a fresh vein with
/// the faces that can attach; false when none can.
fn regrow<A: LevelAccess>(access: &mut A, pos: BlockPos, existing: BlockState, faces: u8) -> bool {
    let mut new = Block::from_name("minecraft:sculk_vein").expect("vein").default_state();
    let mut has_one = false;
    for dir in 0..6u8 {
        if faces & (1 << dir) != 0 && can_attach_to(&*access, dir, step(pos, dir)) {
            new = crate::blocks::set(new, DIRECTIONS[dir as usize].0, "true");
            has_one = true;
        }
    }
    if !has_one {
        return false;
    }
    if existing.physics().has_fluid {
        new = crate::blocks::set(new, "waterlogged", "true");
    }
    let _ = access.set_block(pos, new, flags::UPDATE_ALL);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The 18-entry neighbour order: z outermost, x fastest
    /// (`BlockPos.betweenClosedStream`, `BlockPos`).
    #[test]
    fn neighbour_order_matches_vanilla_iteration() {
        let n = non_corner_neighbours();
        assert_eq!(n.len(), 18);
        // z=-1 layer: (0,-1,-1); (-1,0,-1),(0,0,-1),(1,0,-1); (0,1,-1).
        assert_eq!(n[0], (0, -1, -1));
        assert_eq!(&n[1..4], &[(-1, 0, -1), (0, 0, -1), (1, 0, -1)]);
        assert_eq!(n[4], (0, 1, -1));
        // z=1 layer ends with (0,1,1) (the x=±1 cells at y=1 are corners).
        assert_eq!(n[17], (0, 1, 1));
        assert!(!n.contains(&(0, 0, 0)));
    }

    /// `Util.shuffle` (`Util`) on a scripted source: with
    /// `nextInt(i)` returning `i - 1` every step, the list is unchanged; with
    /// 0 every step, the first element sinks to the end and rotates down.
    struct Script(Vec<i32>, usize);
    impl RandomCursorSource for Script {
        fn next_int_bound(&mut self, bound: i32) -> i32 {
            let v = self.0[self.1] % bound;
            self.1 += 1;
            v
        }
    }

    #[test]
    fn shuffle_is_fisher_yates_from_the_top() {
        let items = [10, 11, 12, 13];
        // i=4: swap(3, r0); i=3: swap(2, r1); i=2: swap(1, r2).
        let mut keep_last = Script(vec![3, 2, 1], 0);
        assert_eq!(shuffled_copy(&items, &mut keep_last), vec![10, 11, 12, 13]);
        let mut all_zero = Script(vec![0, 0, 0], 0);
        // [10,11,12,13] -> swap(3,0) [13,11,12,10] -> swap(2,0) [12,11,13,10]
        // -> swap(1,0) [11,12,13,10].
        assert_eq!(shuffled_copy(&items, &mut all_zero), vec![11, 12, 13, 10]);
    }

    /// `ChargeCursor.mergeWith`: charge adds, the other drains,
    /// the delay takes the minimum.
    #[test]
    fn merge_adds_charge_and_takes_min_delay() {
        let p = BlockPos::new(0, 64, 0);
        let mut a = ChargeCursor { update_delay: 3, ..ChargeCursor::new(p, 400) };
        let mut b = ChargeCursor { update_delay: 1, ..ChargeCursor::new(p, 300) };
        a.merge_with(&mut b);
        assert_eq!(a.charge, 700);
        assert_eq!(b.charge, 0);
        assert_eq!(a.update_delay, 1);
    }

    /// `addCursors`: 2500 charge → 1000 + 1000 + 500, and
    /// [`MAX_CURSORS`] caps the list.
    #[test]
    fn add_cursors_splits_and_caps() {
        let p = BlockPos::new(0, 64, 0);
        let mut v = Vec::new();
        add_cursors(&mut v, p, 2500);
        assert_eq!(v.iter().map(|c| c.charge).collect::<Vec<_>>(), vec![1000, 1000, 500]);
        let mut big = Vec::new();
        add_cursors(&mut big, p, 1000 * 40);
        assert_eq!(big.len(), MAX_CURSORS);
    }

    /// `ChargeCursor.isPosUnreasonable`: chessboard > 1024.
    #[test]
    fn unreasonable_beyond_chessboard_cap() {
        let origin = BlockPos::new(0, 64, 0);
        assert!(!ChargeCursor::new(BlockPos::new(1024, 64, 0), 1).is_pos_unreasonable(origin));
        assert!(ChargeCursor::new(BlockPos::new(1025, 64, 0), 1).is_pos_unreasonable(origin));
    }

    /// `DEFAULT.updateDecayDelay` (`SculkBehaviour`) and the
    /// config constants (`SculkSpreader`).
    #[test]
    fn decay_and_config_constants() {
        assert_eq!(Behaviour::Default.update_decay_delay(0), 0);
        assert_eq!(Behaviour::Default.update_decay_delay(1), 0);
        assert_eq!(Behaviour::Default.update_decay_delay(5), 4);
        assert_eq!(SpreaderConfig::LEVEL.charge_decay_rate, 10);
        assert_eq!(SpreaderConfig::LEVEL.additional_decay_rate, 5);
        assert_eq!(SpreaderConfig::WORLDGEN.growth_spawn_cost, 50);
        assert!(SpreaderConfig::WORLDGEN.is_world_generation);
    }

    /// `isMovementUnobstructed`: a face step is always open; a
    /// diagonal is blocked only when both candidate faces are sturdy.
    #[test]
    fn movement_obstruction_rule() {
        let from = BlockPos::new(0, 0, 0);
        let face_step = BlockPos::new(1, 0, 0);
        assert!(is_movement_unobstructed(from, face_step, |_, _| true));
        let diag = BlockPos::new(1, 1, 0);
        // dy != 0, dx != 0: open if the X face or the Y face is not sturdy.
        assert!(!is_movement_unobstructed(from, diag, |_, _| true));
        // Open via the east test cell (queried for west, dir 4) or the up
        // test cell (queried for down, dir 0).
        assert!(is_movement_unobstructed(from, diag, |_, d| d != 4));
        assert!(is_movement_unobstructed(from, diag, |_, d| d != 0));
    }
}

#[cfg(test)]
mod behaviour_tests {
    use super::*;
    use mc_data::block::Block;

    fn state(name: &str) -> BlockState {
        Block::from_name(name).expect(name).default_state()
    }

    /// Hand trace, LEVEL (noGrowthRadius 4): dist 10 → outer (10-4)² = 36,
    /// maxReach (24-4)² = 400, factor 0.09, 100 * 0.09 * 0.5 = 4.5 → 4.
    /// charge 1 → 0.045 → clamped to 1. dist 30 → factor clamps to 1 →
    /// 100 * 1 * 0.5 = 50 (`SculkBlock.getDecayPenalty`).
    #[test]
    fn decay_penalty_hand_traced() {
        let origin = BlockPos::new(0, 64, 0);
        assert_eq!(decay_penalty(SpreaderConfig::LEVEL, BlockPos::new(10, 64, 0), origin, 100), 4);
        assert_eq!(decay_penalty(SpreaderConfig::LEVEL, BlockPos::new(10, 64, 0), origin, 1), 1);
        assert_eq!(decay_penalty(SpreaderConfig::LEVEL, BlockPos::new(30, 64, 0), origin, 100), 50);
    }

    /// `getBlockBehaviour` and `instanceof SculkBehaviour`.
    #[test]
    fn behaviour_dispatch_by_block() {
        assert_eq!(behaviour_of(state("minecraft:sculk")), Behaviour::Sculk);
        assert_eq!(behaviour_of(state("minecraft:sculk_vein")), Behaviour::Vein);
        assert_eq!(behaviour_of(state("minecraft:stone")), Behaviour::Default);
        assert!(is_sculk_behaviour(state("minecraft:sculk")));
        assert!(!is_sculk_behaviour(state("minecraft:stone")));
    }

    /// `SculkBlock.canChangeBlockStateOnSpread` is false; the
    /// vein and DEFAULT keep the interface default true.
    #[test]
    fn sculk_does_not_refresh_state_after_spread() {
        assert!(!Behaviour::Sculk.can_change_block_state_on_spread());
        assert!(Behaviour::Vein.can_change_block_state_on_spread());
        assert!(Behaviour::Default.can_change_block_state_on_spread());
    }

    /// The sculk block's decay delay is the interface default 1
    /// (`SculkBehaviour`); the vein inherits it.
    #[test]
    fn sculk_decay_delay_is_default_one() {
        assert_eq!(Behaviour::Sculk.update_decay_delay(7), 1);
        assert_eq!(Behaviour::Vein.update_decay_delay(7), 1);
        assert_eq!(Behaviour::Default.update_decay_delay(7), 6);
    }

    /// `dist_sqr_i64` — integer squared distance.
    #[test]
    fn dist_sqr_is_exact() {
        assert_eq!(dist_sqr_i64(BlockPos::new(1, 2, 2), BlockPos::new(0, 0, 0)), 9);
    }
}

#[cfg(test)]
mod multiface_tests {
    use super::*;

    /// `SpreadType.getSpreadPos` (`MultifaceSpreader` enum bodies) on a
    /// hand trace: source (0,64,0), spread north (2), from down (0).
    #[test]
    fn spread_type_geometry() {
        let src = BlockPos::new(0, 64, 0);
        // SAME_POSITION: the source cell, entered on the spread face.
        assert_eq!(SpreadType::SamePosition.spread_pos(src, 2, 0), SpreadPos { pos: src, face: 2 });
        // SAME_PLANE: one step along the spread, entered on the start face.
        assert_eq!(
            SpreadType::SamePlane.spread_pos(src, 2, 0),
            SpreadPos { pos: BlockPos::new(0, 64, -1), face: 0 }
        );
        // WRAP_AROUND: step along the spread then the start face, entered on
        // the opposite of the spread (north -> south = 3).
        assert_eq!(
            SpreadType::WrapAround.spread_pos(src, 2, 0),
            SpreadPos { pos: BlockPos::new(0, 63, -1), face: 3 }
        );
    }

    /// `MultifaceSpreader.DEFAULT_SPREAD_ORDER` and the same-space
    /// order (`SculkVeinBlock`).
    #[test]
    fn spread_orders() {
        assert_eq!(DEFAULT_SPREAD_ORDER, [SpreadType::SamePosition, SpreadType::SamePlane, SpreadType::WrapAround]);
        assert_eq!(SAME_POSITION_ORDER, [SpreadType::SamePosition]);
    }

    /// `SpreadConfig.canSpreadFrom` default (`MultifaceSpreader`): a
    /// non-vein block is a valid source on every face; a vein only from its
    /// own faces.
    #[test]
    fn can_spread_from_rule() {
        let stone = Block::from_name("minecraft:stone").unwrap().default_state();
        let vein = Block::from_name("minecraft:sculk_vein").unwrap().default_state();
        assert!(can_spread_from(stone, 0));
        assert!(!can_spread_from(vein, 0), "a vein with no faces is no source");
        let vein_up = crate::blocks::set(vein, "up", "true");
        assert!(can_spread_from(vein_up, 1));
        assert!(!can_spread_from(vein_up, 0));
    }
}
