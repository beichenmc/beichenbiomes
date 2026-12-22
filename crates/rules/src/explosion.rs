//! Explosion math — `world/level/ServerExplosion` + `Explosion` +
//! `ExplosionDamageCalculator` + `SimpleExplosionDamageCalculator`
//! for vanilla 26.1.2.
//!
//! Block access is via a `Fn(BlockPos) -> BlockState` closure — the world
//! layer supplies the chunk lookup. Determinism: the caller feeds `random`.

use std::cell::RefCell;

use mc_data::block::BlockState;
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_data::tags;
use rustc_hash::FxHashSet;

const CACHE_DIM: i32 = 24;
const CACHE_HALF: i32 = CACHE_DIM / 2;
const CACHE_VOL: usize = (CACHE_DIM as usize) * (CACHE_DIM as usize) * (CACHE_DIM as usize);
const SEEN_WORDS: usize = CACHE_VOL.div_ceil(64);

const FLAG_IN_BOUNDS: u8 = 1 << 0;
const FLAG_HAS_RESISTANCE: u8 = 1 << 1;
const FLAG_CAN_EXPLODE: u8 = 1 << 2;

struct ExplosionRayScratch {
    epoch: u32,
    stamp: Box<[u32; CACHE_VOL]>,
    drain: Box<[f32; CACHE_VOL]>,
    flags: Box<[u8; CACHE_VOL]>,
}

impl ExplosionRayScratch {
    fn new() -> Self {
        Self {
            epoch: 0,
            stamp: vec![0u32; CACHE_VOL].into_boxed_slice().try_into().expect("CACHE_VOL"),
            drain: vec![0.0f32; CACHE_VOL].into_boxed_slice().try_into().expect("CACHE_VOL"),
            flags: vec![0u8; CACHE_VOL].into_boxed_slice().try_into().expect("CACHE_VOL"),
        }
    }

    #[inline]
    fn next_epoch(&mut self) -> u32 {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.stamp.fill(0);
            self.epoch = 1;
        }
        self.epoch
    }
}

thread_local! {
    static EXPLOSION_RAY_SCRATCH: RefCell<ExplosionRayScratch> = RefCell::new(ExplosionRayScratch::new());
}

/// `ServerExplosion` ray-cast loop bound — 16³ shell rays
/// (`ServerExplosion`).
pub const RAY_COUNT: i32 = 16;
/// Ray step length `0.30000001192092896` (`ServerExplosion`).
pub const RAY_STEP: f64 = 0.30000001192092896;
/// Per-step intensity decay (`ServerExplosion`).
pub const RAY_DECAY: f32 = 0.22500001;
/// Resistance drain factor `(resistance + 0.3) * 0.3` (`ServerExplosion`).
pub const RESISTANCE_BIAS: f32 = 0.3;
/// Initial per-ray power range `radius * (0.7 + rand*0.6)` (`ServerExplosion`).
pub const RAY_POWER_MIN: f32 = 0.7;
/// See above.
pub const RAY_POWER_RANGE: f32 = 0.6;
/// Minimum radius for entity effects (`ServerExplosion`).
pub const MIN_RADIUS: f32 = 1.0E-5;
/// `LARGE_EXPLOSION_RADIUS` (`ServerExplosion`).
pub const LARGE_EXPLOSION_RADIUS: f32 = 2.0;
/// Item stack merge cap (`ServerExplosion`).
pub const MAX_DROPS_PER_COMBINED_STACK: i32 = 16;

/// `PrimedTnt.DEFAULT_EXPLOSION_POWER` (`PrimedTnt`).
pub const TNT_POWER: f32 = 4.0;
/// `PrimedTnt.DEFAULT_FUSE_TIME` (`PrimedTnt`).
pub const TNT_FUSE: i32 = 80;
/// `MinecartTNT.DEFAULT_EXPLOSION_POWER_BASE` (`MinecartTNT`).
pub const TNT_MINECART_POWER_BASE: f32 = 4.0;
/// `MinecartTNT.DEFAULT_EXPLOSION_SPEED_FACTOR` (`MinecartTNT`).
pub const TNT_MINECART_SPEED_FACTOR: f32 = 1.0;
/// `MinecartTNT` primed fuse (`primeFuse` `fuse = 80`, `MinecartTNT`).
pub const TNT_MINECART_FUSE: i32 = 80;
/// `MinecartTNT` destroy fuse range `rand(20)+rand(20)` (`MinecartTNT`).
pub const TNT_MINECART_DESTROY_FUSE_MAX: i32 = 20;
/// Min horizontal speed² for collision detonation
/// (`MinecartTNT` `>= 0.009999999776482582` ≈ 0.1²).
pub const TNT_MINECART_COLLISION_SPEED_SQ: f64 = 0.009999999776482582;
/// `MinecartTNT` fall-detonate threshold + power
/// (`MinecartTNT`): `d >= 3 → power=(d/10)²` used as `speedSqr`.
pub const TNT_MINECART_FALL_THRESHOLD: f64 = 3.0;
/// `MinecartTNT` speed cap for power scaling (`MinecartTNT`).
pub const TNT_MINECART_SPEED_CAP: f64 = 5.0;

/// `Explosion.BlockInteraction` (`Explosion`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlockInteraction {
    /// `KEEP` — no block interaction.
    Keep,
    /// `DESTROY` — blocks destroyed, drops kept (1.0 chance per item).
    Destroy,
    /// `DESTROY_WITH_DECAY` — blocks destroyed, drops at `1/radius` chance.
    DestroyWithDecay,
    /// `TRIGGER_BLOCK` — blocks are triggered (buttons/tnt) but not destroyed.
    TriggerBlock,
}

impl BlockInteraction {
    /// `shouldAffectBlocklikeEntities` (`Explosion.BlockInteraction`).
    #[inline]
    pub fn should_affect_blocklike_entities(self) -> bool {
        matches!(self, BlockInteraction::Destroy | BlockInteraction::DestroyWithDecay)
    }
}

/// `Level.ExplosionInteraction` → `BlockInteraction` (`ServerLevel`).
/// `NONE → KEEP`, `BLOCK`/`MOB`/`TNT` → destroy(-with-decay per gamerule),
/// `TRIGGER → TRIGGER_BLOCK`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExplosionInteraction {
    /// `NONE`.
    None,
    /// `BLOCK` (non-mob).
    Block,
    /// `MOB` (griefing-gated; caller resolves `mobGriefing`).
    Mob {
        /// Whether `mobGriefing` is on — false → `KEEP`.
        mob_griefing: bool,
    },
    /// `TNT`.
    Tnt,
    /// `TRIGGER`.
    Trigger,
}

/// Map a level `ExplosionInteraction` to `BlockInteraction`.
#[inline]
pub fn block_interaction(interaction: ExplosionInteraction, drop_decay_gamerule: bool) -> BlockInteraction {
    match interaction {
        ExplosionInteraction::None => BlockInteraction::Keep,
        ExplosionInteraction::Block | ExplosionInteraction::Tnt => {
            if drop_decay_gamerule {
                BlockInteraction::DestroyWithDecay
            } else {
                BlockInteraction::Destroy
            }
        }
        ExplosionInteraction::Mob { mob_griefing } => {
            if mob_griefing {
                if drop_decay_gamerule {
                    BlockInteraction::DestroyWithDecay
                } else {
                    BlockInteraction::Destroy
                }
            } else {
                BlockInteraction::Keep
            }
        }
        ExplosionInteraction::Trigger => BlockInteraction::TriggerBlock,
    }
}

/// `ServerExplosion.interactsWithBlocks` (`ServerExplosion`):
/// any interaction except `KEEP` runs the block pass.
#[inline]
pub fn interacts_with_blocks(interaction: BlockInteraction) -> bool {
    interaction != BlockInteraction::Keep
}

/// `ServerExplosion.isSmall` (`ServerExplosion`).
#[inline]
pub fn is_small(radius: f32, interaction: BlockInteraction) -> bool {
    radius < LARGE_EXPLOSION_RADIUS || !interacts_with_blocks(interaction)
}

/// How the damage/resistance lookup behaves — `ExplosionDamageCalculator`
/// (`ExplosionDamageCalculator` base; `EntityBasedExplosionDamageCalculator`
/// delegates to the source entity — creepers ignore explosions from other
/// creepers, `MinecartTNT` zeroes rails while primed). Callers provide the
/// source entity's resistance override when needed; default is the base.
#[derive(Clone, Copy, Debug)]
pub struct ExplosionDamageCalculator {
    /// `explodesBlocks` — `shouldBlockExplode` result of the base and `SimpleExplosionDamageCalculator`.
    pub explodes_blocks: bool,
    /// `damagesEntities` — `shouldDamageEntity` result.
    pub damages_entities: bool,
    /// `knockbackMultiplier` — `Some(v)` overrides the default `1.0`.
    /// `None` → `getKnockbackMultiplier` base (`1.0`, or `0.0` for a creative
    /// flying player — handled by the caller).
    pub knockback_multiplier: Option<f32>,
    /// `immuneBlocks` — `blocks_wind_charge_explosions`-style block immunity;
    /// when present, resistance = `3600000` for members, `empty` for others.
    pub immune_block_tag: Option<&'static str>,
    /// Position-keyed resistance override: the cell at `pos` resists with the given value
    /// whatever its block is (`RespawnAnchorBlock.explode`'s calculator,
    /// `RespawnAnchorBlock`, returns `Blocks.WATER`'s resistance at the anchor
    /// when water would flow into it). `None` for every other source. Checked before the
    /// immune tag and the base resistance, as the overriding method is in vanilla.
    pub position_resistance: Option<(BlockPos, f32)>,
    /// The source entity's block hook, if the calculator is an `EntityBasedExplosionDamageCalculator`
    /// (or the one anonymous calculator that carries the same shape).
    pub block_hook: BlockHook,
    /// `SimpleExplosionDamageCalculator` (`SimpleExplosionDamageCalculator`): the only calculator whose
    /// `getKnockbackMultiplier` zeroes a creative flyer. Wind charges and `ExplodeEffect` use it; TNT, creepers and the
    /// respawn anchor do not.
    pub simple: bool,
}

/// Block hooks of a source entity (`EntityBasedExplosionDamageCalculator` forwards
/// `getBlockExplosionResistance` and `shouldBlockExplode` to `Entity`), plus the one anonymous
/// calculator with the same shape, `PrimedTnt.USED_PORTAL_DAMAGE_CALCULATOR`. The hook is only
/// built for the source state it applies to: an unprimed minecart is `None`, a non-dangerous skull is `None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockHook {
    /// No hook.
    None,
    /// A primed `MinecartTNT` (`MinecartTNT`): rails and the blocks with rails above them
    /// resist nothing and are not blown up.
    PrimedMinecartTnt,
    /// A dangerous `WitherSkull` (`WitherSkull`): `min(0.8, resistance)` on `WitherBoss.canDestroy` blocks.
    DangerousWitherSkull,
    /// `PrimedTnt.USED_PORTAL_DAMAGE_CALCULATOR` (`PrimedTnt`): nether portal cells resist nothing and
    /// are not blown up.
    UsedPortalTnt,
}

/// Vanilla default — `EXPLOSION_DAMAGE_CALCULATOR` (`ServerExplosion`).
pub const DEFAULT_DAMAGE_CALCULATOR: ExplosionDamageCalculator = ExplosionDamageCalculator {
    explodes_blocks: true,
    damages_entities: true,
    knockback_multiplier: None,
    immune_block_tag: None,
    position_resistance: None,
    block_hook: BlockHook::None,
    simple: false,
};

/// `SimpleExplosionDamageCalculator` used by the **player wind charge**
/// (`WindCharge`, `kb` 1.22): blocks "explode" (blocklist only —
/// `immuneBlocks` #blocks_wind_charge_explosions → 3.6M resistance means the
/// ray actually *stops* on them, not breaks), `damagesEntities` false: knockback only.
pub const WIND_CHARGE_CALCULATOR: ExplosionDamageCalculator = ExplosionDamageCalculator {
    explodes_blocks: true,
    damages_entities: false,
    knockback_multiplier: Some(1.22),
    immune_block_tag: Some("blocks_wind_charge_explosions"),
    position_resistance: None,
    block_hook: BlockHook::None,
    simple: true,
};

/// `SimpleExplosionDamageCalculator` for the **breeze wind charge**
/// (`AbstractWindCharge`): `damagesEntities` false, `kb` default (None).
pub const BREEZE_WIND_CHARGE_CALCULATOR: ExplosionDamageCalculator = ExplosionDamageCalculator {
    explodes_blocks: true,
    damages_entities: false,
    knockback_multiplier: None,
    immune_block_tag: Some("blocks_wind_charge_explosions"),
    position_resistance: None,
    block_hook: BlockHook::None,
    simple: true,
};

/// `PrimedTnt` default (`TNT_EXPLOSION_DROP_DECAY` decides destroy-with-decay
/// at the caller level).
pub const TNT_CALCULATOR: ExplosionDamageCalculator = DEFAULT_DAMAGE_CALCULATOR;

/// `MinecartTNT` while primed (`fuse >= 0`): the entity-based calculator
/// whose block hook zeroes explosion resistance on rails — and on the
/// blocks with rails above them — and refuses to blow those cells up, so a
/// primed cart's blast passes over its own trackbed while ordinary blocks
/// in the same blast still break. An unprimed cart keeps
/// [`TNT_CALCULATOR`]; the caller picks by the cart's fuse state.
pub const TNT_MINECART_CALCULATOR: ExplosionDamageCalculator = ExplosionDamageCalculator {
    explodes_blocks: true,
    damages_entities: true,
    knockback_multiplier: None,
    immune_block_tag: None,
    position_resistance: None,
    block_hook: BlockHook::PrimedMinecartTnt,
    simple: false,
};

impl ExplosionDamageCalculator {
    /// `getBlockExplosionResistance` (`ExplosionDamageCalculator`, `SimpleExplosionDamageCalculator`):
    /// `None` for an empty cell or one the calculator leaves out, else the resistance the ray subtracts. `above` reads the
    /// block one cell up; only the minecart hook asks for it.
    pub fn block_explosion_resistance(
        &self,
        pos: BlockPos,
        state: BlockState,
        fluid_resistance: f32,
        is_air_and_empty_fluid: bool,
        above: impl FnOnce() -> BlockState,
    ) -> Option<f32> {
        if let Some((at, resistance)) = self.position_resistance {
            if at == pos {
                return Some(resistance);
            }
        }
        let base = if let Some(tag) = self.immune_block_tag {
            if tags::block_contains(tag, state.block().0) {
                Some(3_600_000.0)
            } else {
                None
            }
        } else if is_air_and_empty_fluid {
            None
        } else {
            Some(state.physics().explosion_resistance.max(fluid_resistance))
        };
        match self.block_hook {
            BlockHook::None => base,
            BlockHook::PrimedMinecartTnt => base.map(|r| if rails_block(state) || rails_block(above()) { 0.0 } else { r }),
            BlockHook::DangerousWitherSkull => base.map(|r| if wither_can_destroy(state) { r.min(0.8) } else { r }),
            BlockHook::UsedPortalTnt => {
                if is_nether_portal(state) {
                    None
                } else {
                    base
                }
            }
        }
    }

    /// `shouldBlockExplode` (`ExplosionDamageCalculator`, `SimpleExplosionDamageCalculator`), with the
    /// source entity's override (`EntityBasedExplosionDamageCalculator`) applied through `block_hook`.
    pub fn should_block_explode(&self, state: BlockState, above: impl FnOnce() -> BlockState) -> bool {
        if !self.explodes_blocks {
            return false;
        }
        match self.block_hook {
            BlockHook::None | BlockHook::DangerousWitherSkull => true,
            BlockHook::PrimedMinecartTnt => !(rails_block(state) || rails_block(above())),
            BlockHook::UsedPortalTnt => !is_nether_portal(state),
        }
    }

    /// `shouldDamageEntity`.
    #[inline]
    pub fn should_damage_entity(&self) -> bool {
        self.damages_entities
    }

    /// `getKnockbackMultiplier` (`SimpleExplosionDamageCalculator`): a `Simple` calculator forces 0 for a
    /// creative flyer (`player.getAbilities().flying`); the base and entity-based calculators do not
    /// (`ExplosionDamageCalculator`), so a TNT blast still pushes one.
    #[inline]
    pub fn knockback_multiplier(&self, creative_flying: bool) -> f32 {
        if creative_flying && self.simple {
            0.0
        } else {
            self.knockback_multiplier.unwrap_or(1.0)
        }
    }

    /// `getEntityDamageAmount` (`ExplosionDamageCalculator`):
    /// `pow = (1 - dist/(2r)) * exposure`; `(pow²+pow)/2 * 7 * 2r + 1`.
    pub fn entity_damage_amount(&self, radius: f32, distance: f64, exposure: f32) -> f32 {
        let double_radius = radius * 2.0;
        let dist = distance / double_radius as f64;
        let pow = (1.0 - dist) * exposure as f64;
        ((pow * pow + pow) / 2.0 * 7.0 * double_radius as f64 + 1.0) as f32
    }
}

// ---------------------------------------------------------------------------
// Ray-cast block destruction (`ServerExplosion.calculateExplodedPositions`)
// ---------------------------------------------------------------------------

/// `calculateExplodedPositions` (`ServerExplosion`).
///
/// `get_block`/`get_fluid_resistance`/`is_in_world_bounds` are world lookups;
/// `position_resistance` pins one cell's resistance (`RespawnAnchorBlock`'s water), and `should_block_explode_state` is per-source
/// entity hooks (`EntityBasedExplosionDamageCalculator` — creepers can't
/// destroy creeper-ignited terrain, primed TNT carts ignore rails).
///
/// Paper `ServerExplosion` #9 (26.2): the gather predicate is
/// `remainingPower > 0.0F && block.isDestroyable() && this.damageCalculator
/// .shouldBlockExplode(…)`, so `is_destroyable` is Paper's
/// `Block.isDestroyable()` at the collection site (`Block` #0:
/// barrier, bedrock, end portal / frame / gateway, the three command blocks,
/// structure block, jigsaw — refused unless
/// `unsupportedSettings.allowPermanentBlockBreakExploits`). The predicate can
/// only shrink the list; vanilla passes `|_| true`.
///
/// Returns the positions to blow up — duplicates impossible (vanilla `HashSet`).
pub fn calculate_exploded_positions<G, F, B, D>(
    center: Vec3,
    radius: f32,
    calculator: &ExplosionDamageCalculator,
    mut get_block: G,
    mut get_fluid_resistance: F,
    is_in_world_bounds: B,
    is_destroyable: D,
    random: &mut mc_random::LegacyRandomSource,
) -> Vec<BlockPos>
where
    G: FnMut(BlockPos) -> BlockState,
    F: FnMut(BlockPos) -> f32,
    B: Fn(BlockPos) -> bool,
    D: Fn(BlockState) -> bool,
{
    let mut out = Vec::new();
    let is_air_and_empty = |s: BlockState, fluid: f32| s.is_air() && fluid == 0.0;

    let origin_x = center.x.floor() as i32 - CACHE_HALF;
    let origin_y = center.y.floor() as i32 - CACHE_HALF;
    let origin_z = center.z.floor() as i32 - CACHE_HALF;

    // Fast stack bitset for `seen` inside the 24x24x24 window around `center`
    // (covers all vanilla explosions up to radius ~6.8 with zero hashing);
    // oversized custom explosions spill overflow coordinates into `seen_overflow`.
    let mut seen_bits = [0u64; SEEN_WORDS];
    let mut seen_overflow: Option<FxHashSet<BlockPos>> = None;

    EXPLOSION_RAY_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let epoch = scratch.next_epoch();
        let ExplosionRayScratch { stamp, drain: drain_tbl, flags: flags_tbl, .. } = &mut *scratch;

        let mut eval_cell = |pos: BlockPos| -> (u8, f32) {
            if !is_in_world_bounds(pos) {
                return (0, 0.0);
            }
            let block = get_block(pos);
            let fluid_res = get_fluid_resistance(pos);
            let resistance = calculator.block_explosion_resistance(
                pos,
                block,
                fluid_res,
                is_air_and_empty(block, fluid_res),
                || get_block(BlockPos::new(pos.x, pos.y + 1, pos.z)),
            );
            let mut f = FLAG_IN_BOUNDS;
            let drain = match resistance {
                Some(r) => {
                    f |= FLAG_HAS_RESISTANCE;
                    (r + RESISTANCE_BIAS) * 0.3
                }
                None => 0.0,
            };
            if is_destroyable(block)
                && calculator.should_block_explode(block, || get_block(BlockPos::new(pos.x, pos.y + 1, pos.z)))
            {
                f |= FLAG_CAN_EXPLODE;
            }
            (f, drain)
        };

        for xx in 0..RAY_COUNT {
            for yy in 0..RAY_COUNT {
                for zz in 0..RAY_COUNT {
                    // shell only
                    if xx != 0 && xx != RAY_COUNT - 1 && yy != 0 && yy != RAY_COUNT - 1 && zz != 0 && zz != RAY_COUNT - 1 {
                        continue;
                    }
                    // `ServerExplosion.calculateExplodedPositions` (`ServerExplosion`) builds each component as float
                    // (`xx / 15.0F * 2.0F - 1.0F`) and widens it to the double `xd`; the f64 form differs in the last bits.
                    let mut xd = f64::from(xx as f32 / 15.0 * 2.0 - 1.0);
                    let mut yd = f64::from(yy as f32 / 15.0 * 2.0 - 1.0);
                    let mut zd = f64::from(zz as f32 / 15.0 * 2.0 - 1.0);
                    let d = (xd * xd + yd * yd + zd * zd).sqrt();
                    xd /= d;
                    yd /= d;
                    zd /= d;
                    let step_x = xd * RAY_STEP;
                    let step_y = yd * RAY_STEP;
                    let step_z = zd * RAY_STEP;
                    let mut remaining = radius * (RAY_POWER_MIN + random.next_float() * RAY_POWER_RANGE);
                    let mut xp = center.x;
                    let mut yp = center.y;
                    let mut zp = center.z;

                    // Last-voxel register cache: consecutive 0.3-block steps stay in the
                    // same voxel 3-4x in a row, avoiding even the L1 cache lookup.
                    let mut last_pos = BlockPos::new(i32::MIN, i32::MIN, i32::MIN);
                    let mut last_flags = 0u8;
                    let mut last_drain = 0.0f32;
                    let mut last_idx = usize::MAX;

                    while remaining > 0.0 {
                        let pos = BlockPos::new(
                            xp.floor() as i32,
                            yp.floor() as i32,
                            zp.floor() as i32,
                        );
                        let (cell_flags, cell_drain, cache_idx) = if pos == last_pos {
                            (last_flags, last_drain, last_idx)
                        } else {
                            let rx = pos.x.wrapping_sub(origin_x);
                            let ry = pos.y.wrapping_sub(origin_y);
                            let rz = pos.z.wrapping_sub(origin_z);
                            let (f, dr, idx) = if (rx as u32) < (CACHE_DIM as u32)
                                && (ry as u32) < (CACHE_DIM as u32)
                                && (rz as u32) < (CACHE_DIM as u32)
                            {
                                let idx = ((ry as usize * CACHE_DIM as usize) + rz as usize) * CACHE_DIM as usize
                                    + rx as usize;
                                if stamp[idx] == epoch {
                                    (flags_tbl[idx], drain_tbl[idx], idx)
                                } else {
                                    let (f, dr) = eval_cell(pos);
                                    stamp[idx] = epoch;
                                    flags_tbl[idx] = f;
                                    drain_tbl[idx] = dr;
                                    (f, dr, idx)
                                }
                            } else {
                                let (f, dr) = eval_cell(pos);
                                (f, dr, usize::MAX)
                            };
                            last_pos = pos;
                            last_flags = f;
                            last_drain = dr;
                            last_idx = idx;
                            (f, dr, idx)
                        };

                        if (cell_flags & FLAG_IN_BOUNDS) == 0 {
                            break;
                        }
                        if (cell_flags & FLAG_HAS_RESISTANCE) != 0 {
                            remaining -= cell_drain;
                        }
                        if remaining > 0.0 && (cell_flags & FLAG_CAN_EXPLODE) != 0 {
                            if cache_idx != usize::MAX {
                                let word = cache_idx >> 6;
                                let bit = 1u64 << (cache_idx & 63);
                                if (seen_bits[word] & bit) == 0 {
                                    seen_bits[word] |= bit;
                                    out.push(pos);
                                }
                            } else if seen_overflow.get_or_insert_with(FxHashSet::default).insert(pos) {
                                out.push(pos);
                            }
                        }
                        xp += step_x;
                        yp += step_y;
                        zp += step_z;
                        remaining -= RAY_DECAY;
                    }
                }
            }
        }
    });
    // `new ObjectArrayList(toBlowSet)`: the blast list is the HashSet's iteration order (ServerExplosion).
    mc_data::javahash::hash_set_order(&out)
}

/// `Util.shuffle(list, random)` (Util): from the end of the list, swap each slot with `nextInt(i)`.
pub fn shuffle<T>(list: &mut [T], random: &mut mc_random::LegacyRandomSource) {
    for i in (2..=list.len()).rev() {
        let swap_to = random.next_int_bound(i as i32) as usize;
        list.swap(i - 1, swap_to);
    }
}

// ---------------------------------------------------------------------------
// Exposure (`ServerExplosion.getSeenPercent`) + entity damage/knockback
// ---------------------------------------------------------------------------

/// `ServerExplosion.getSeenPercent` (`ServerExplosion`).
///
/// `clip(from, to)` returns `true` when the ray reaches `to` unobstructed
/// (vanilla `ClipContext.Block.COLLIDER` + `Fluid.NONE` → `HitResult.MISS`);
/// supply a world ray-cast closure.
pub fn get_seen_percent<Clip>(center: Vec3, entity_bb: &Aabb, mut clip: Clip) -> f32
where
    Clip: FnMut(Vec3, Vec3) -> bool,
{
    let xs = 1.0 / ((entity_bb.max_x - entity_bb.min_x) * 2.0 + 1.0);
    let ys = 1.0 / ((entity_bb.max_y - entity_bb.min_y) * 2.0 + 1.0);
    let zs = 1.0 / ((entity_bb.max_z - entity_bb.min_z) * 2.0 + 1.0);
    let x_offset = (1.0 - (1.0 / xs).floor() * xs) / 2.0;
    let z_offset = (1.0 - (1.0 / zs).floor() * zs) / 2.0;
    if xs < 0.0 || ys < 0.0 || zs < 0.0 {
        return 0.0;
    }
    let mut hits = 0u32;
    let mut count = 0u32;
    let mut xx = 0.0;
    while xx <= 1.0 {
        let mut yy = 0.0;
        while yy <= 1.0 {
            let mut zz = 0.0;
            while zz <= 1.0 {
                let x = lerp(xx, entity_bb.min_x, entity_bb.max_x);
                let y = lerp(yy, entity_bb.min_y, entity_bb.max_y);
                let z = lerp(zz, entity_bb.min_z, entity_bb.max_z);
                if clip(Vec3::new(x + x_offset, y, z + z_offset), center) {
                    hits += 1;
                }
                count += 1;
                zz += zs;
            }
            yy += ys;
        }
        xx += xs;
    }
    hits as f32 / count as f32
}

/// `Mth.lerp(factor, a, b)`.
#[inline]
fn lerp(t: f64, a: f64, b: f64) -> f64 {
    a + t * (b - a)
}

/// One entity hit by `hurtEntities` (`ServerExplosion`).
#[derive(Clone, Copy, Debug)]
pub struct EntityExplosionHit {
    /// `damageCalculator.getEntityDamageAmount` when `shouldDamageEntity`.
    pub damage: Option<f32>,
    /// Knockback vector to `entity.push(...)`.
    pub knockback: Vec3,
    /// `hitPlayers` entry — the knockback packet payload for players.
    pub player_knockback: Option<Vec3>,
}

/// `hurtEntities` per-entity decision (`ServerExplosion`).
///
/// - `distance` — `sqrt(distanceToSqr(center))` (vanilla computes the same).
/// - `is_tnt` — PrimedTnt uses `position()` not eye pos for the direction.
/// - `player_flying` — `Player.getAbilities().flying`; zeroes the knockback
///   multiplier in `SimpleExplosionDamageCalculator.getKnockbackMultiplier`.
/// - `is_living` — `EXPLOSION_KNOCKBACK_RESISTANCE` attribute exists only on
///   living entities.
/// - `hit_players` — `!isSpectator() && (!isCreative() || !isFlying())`,
///   whether this entity lands in `hitPlayers` (knockback packet).
///
/// Returns `None` when vanilla skips the entity (`ignoreExplosion` or out of
/// reach).
#[allow(clippy::too_many_arguments)]
pub fn hurt_entity(
    center: Vec3,
    radius: f32,
    calculator: &ExplosionDamageCalculator,
    distance: f64,
    entity_pos: Vec3,
    eye_pos: Vec3,
    is_tnt: bool,
    player_flying: bool,
    is_living: bool,
    explosion_knockback_resistance: f64,
    exposure: f32,
    // `!isSpectator() && (!isCreative() || !isFlying())` — `hitPlayers` gate.
    hit_players: bool,
) -> Option<EntityExplosionHit> {
    let dist = blast_dist(distance, radius);
    if radius < MIN_RADIUS || dist > 1.0 {
        return None;
    }
    let origin = if is_tnt { entity_pos } else { eye_pos };
    let dir = vec_normalize(vec_sub(origin, center));
    let kb_mult = calculator.knockback_multiplier(player_flying);
    let should_damage = calculator.should_damage_entity();
    let exposure = if !should_damage && kb_mult == 0.0 {
        0.0
    } else {
        exposure
    };
    let damage = if should_damage {
        Some(calculator.entity_damage_amount(radius, distance, exposure))
    } else {
        None
    };
    let kb_resist = if is_living { explosion_knockback_resistance } else { 0.0 };
    let kb_power = (1.0 - dist) * exposure as f64 * kb_mult as f64 * (1.0 - kb_resist);
    let knockback = vec_scale(dir, kb_power);
    let player_knockback = if hit_players { Some(knockback) } else { None };
    Some(EntityExplosionHit {
        damage,
        knockback,
        player_knockback,
    })
}

/// `ServerExplosion.hurtEntities`' reach measure (`ServerExplosion`): `dist = sqrt(distanceToSqr(center))
/// / doubleRadius`, with `doubleRadius = radius * 2.0F` in float. An entity with `dist > 1` is outside the blast, and
/// vanilla never asks it for `getSeenPercent`, so a caller tests reach with this before the exposure raycasts.
#[inline]
pub fn blast_dist(distance: f64, radius: f32) -> f64 {
    let double_radius = radius * 2.0;
    distance / double_radius as f64
}

/// Blast-protection knockback reduction happens through
/// `Attributes.EXPLOSION_KNOCKBACK_RESISTANCE` (`+0.15/level`,
/// `enchantment/blast_protection.json`) — computed upstream by the enchant
/// module and passed in via `explosion_knockback_resistance` (already
/// aggregated). This helper adds the enchant contribution for callers that
/// keep them separate.
#[inline]
pub fn blast_protection_knockback_resistance(blast_protection_level: i32) -> f64 {
    0.15 * blast_protection_level.max(0) as f64
}

// ---------------------------------------------------------------------------
// Drops + fire + full explode sequence
// ---------------------------------------------------------------------------

/// `createFire` (`ServerExplosion`) — `rand%3==0 && isAir &&
/// below.isSolidRender` per blown pos.
pub fn roll_fire(random: &mut mc_random::LegacyRandomSource) -> bool {
    random.next_int_bound(3) == 0
}

/// `DESTROY_WITH_DECAY` drop keep probability per stack —
/// `ApplyExplosionDecay`: `1 / explosion.radius` (`LootContextParams`).
#[inline]
pub fn drop_keep_probability(radius: f32) -> f64 {
    if radius <= 0.0 { 0.0 } else { 1.0 / radius as f64 }
}

/// `Explosion.getIndirectSourceEntity` (`Explosion`) — the entity
/// damage-source indirection rule (TNT→owner, living→self, projectile→owner).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndirectSource {
    /// `PrimedTnt` → its owner.
    TntOwner,
    /// `LivingEntity` → itself.
    LivingSelf,
    /// `Projectile` → its owner (living).
    ProjectileOwner,
    /// None.
    None,
}

#[inline]
fn vec_sub(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.x - b.x, a.y - b.y, a.z - b.z)
}

#[inline]
fn vec_normalize(v: Vec3) -> Vec3 {
    let len = (v.x * v.x + v.y * v.y + v.z * v.z).sqrt();
    // `Vec3.normalize` (`Vec3`): a length under 1e-5 normalizes to the zero vector.
    if len < 9.999999747378752E-6 {
        Vec3::ZERO
    } else {
        Vec3::new(v.x / len, v.y / len, v.z / len)
    }
}

/// `BlockTags.RAILS` (`MinecartTNT`).
fn rails_block(state: BlockState) -> bool {
    tags::block_contains("rails", state.block().0)
}

/// `WitherBoss.canDestroy` (`WitherBoss`): not air and not `#wither_immune`.
fn wither_can_destroy(state: BlockState) -> bool {
    !state.is_air() && !tags::block_contains("wither_immune", state.block().0)
}

/// `state.is(Blocks.NETHER_PORTAL)` (`PrimedTnt`).
fn is_nether_portal(state: BlockState) -> bool {
    state.block().name() == "minecraft:nether_portal"
}

#[inline]
fn vec_scale(v: Vec3, s: f64) -> Vec3 {
    Vec3::new(v.x * s, v.y * s, v.z * s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn air(_: BlockPos) -> BlockState {
        BlockState::AIR
    }
    fn no_fluid(_: BlockPos) -> f32 {
        0.0
    }
    fn in_bounds(_: BlockPos) -> bool {
        true
    }

    #[test]
    fn damage_formula() {
        // ExplosionDamageCalculator.getEntityDamageAmount:
        //   pow = (1 - dist/(2r)) * exposure; dmg = (pow²+pow)/2 * 7 * 2r + 1.
        // TNT r=4, entity at distance 0 exposure 1 → pow=1 → (2)/2*7*8+1 = 57.
        assert_eq!(DEFAULT_DAMAGE_CALCULATOR.entity_damage_amount(4.0, 0.0, 1.0), 57.0);
        // dist = radius → pow=0.5 → (0.25+0.5)/2*56+1 = 21+1 = 22.
        let d = DEFAULT_DAMAGE_CALCULATOR.entity_damage_amount(4.0, 4.0, 1.0);
        assert!((d - 22.0).abs() < 1e-5);
        // exposure 0 → 1.0
        assert_eq!(DEFAULT_DAMAGE_CALCULATOR.entity_damage_amount(4.0, 2.0, 0.0), 1.0);
        // 2r reach → nothing (dist>1 gate lives in hurt_entity)
        assert!(hurt_entity(
            Vec3::ZERO,
            4.0,
            &DEFAULT_DAMAGE_CALCULATOR,
            9.0,
            Vec3::new(9.0, 0.0, 0.0),
            Vec3::new(9.0, 1.0, 0.0),
            false,
            false,
            true,
            0.0,
            1.0,
            false,
        )
        .is_none());
    }

    #[test]
    fn knockback_rule() {
        // (1-dist) * exposure * kb_mult * (1 - kb_resist).
        let hit = hurt_entity(
            Vec3::ZERO,
            4.0,
            &WIND_CHARGE_CALCULATOR,
            1.0,
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            false,
            false,
            true,
            0.0,
            1.0,
            true,
        )
        .unwrap();
        // wind charge doesn't damage but still knocks back.
        assert_eq!(hit.damage, None);
        // dist = 1/8; direction (1,1,0) normalized → y-component = power/√2.
        let expected = (1.0 - 1.0 / 8.0) * 1.22 / std::f64::consts::SQRT_2;
        assert!((hit.knockback.y - expected).abs() < 1e-6);
        // creative flying → kb 0
        let hit = hurt_entity(
            Vec3::ZERO,
            4.0,
            &WIND_CHARGE_CALCULATOR,
            1.0,
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            false,
            true,
            true,
            0.0,
            1.0,
            false,
        )
        .unwrap();
        assert_eq!(hit.knockback, Vec3::ZERO);
        assert_eq!(hit.player_knockback, None);
    }

    #[test]
    fn exposure_sampling_grid() {
        // Player aabb 0.6×1.8×0.6 → xs=1/2.2 ys=1/4.6 zs=1/2.2 → 3×5×3=45
        // samples; fully unobstructed → 1.0.
        let bb = Aabb::new(0.0, 0.0, 0.0, 0.6, 1.8, 0.6);
        let pct = get_seen_percent(Vec3::new(0.3, 0.9, 0.3), &bb, |_, _| true);
        assert_eq!(pct, 1.0);
        // Fully obstructed → 0.
        let pct = get_seen_percent(Vec3::new(0.3, 0.9, 0.3), &bb, |_, _| false);
        assert_eq!(pct, 0.0);
    }

    #[test]
    fn block_raycast_free_space() {
        // Air world → no positions (air has no resistance and isn't blown up —
        // `resistance.isPresent()` false → remaining power only decays but
        // nothing is added since shouldBlockExplode runs but air is still
        // added! Note: vanilla adds air to the set — `shouldBlockExplode`
        // doesn't check air; `BlockBehaviour.onExplosionHit` skips air.
        // So free space DOES produce positions; verify bounded by ray power.
        let blocks = calculate_exploded_positions(
            Vec3::new(0.0, 64.0, 0.0),
            4.0,
            &DEFAULT_DAMAGE_CALCULATOR,
            air,
            no_fluid,
            in_bounds,
            |_| true,
            &mut mc_random::LegacyRandomSource::new(0),
        );
        // r*(0.7..1.3)=2.8..5.2 power, decay 0.225/step → ~6-10 m reach along
        // the ray direction (≈23 max steps * 0.3). All positions lie within
        // ~7 blocks of the center on each axis.
        assert!(!blocks.is_empty());
        for p in &blocks {
            assert!(
                (p.x).abs() <= 7 && (p.z).abs() <= 7 && p.y >= 57 && p.y <= 71,
                "{p:?}"
            );
        }
    }

    #[test]
    fn block_raycast_stone_wall() {
        // Stone explosion_resistance 6.0 → drain (6.3)*0.3 = 1.89/step — a
        // 4-power ray dies after ~2 blocks into stone.
        let stone = stone_state();
        let get = |pos: BlockPos| {
            if pos.x >= 1 { stone } else { BlockState::AIR }
        };
        let blocks = calculate_exploded_positions(
            Vec3::new(0.0, 0.0, 0.0),
            4.0,
            &DEFAULT_DAMAGE_CALCULATOR,
            get,
            no_fluid,
            in_bounds,
            |_| true,
            &mut mc_random::LegacyRandomSource::new(0),
        );
        assert!(!blocks.is_empty());
        // No position should penetrate deeper than ~2 blocks into the wall.
        assert!(blocks.iter().all(|p| p.x <= 2), "{}", blocks.len());
    }

    #[test]
    fn drop_decay() {
        assert_eq!(drop_keep_probability(4.0), 0.25);
        assert_eq!(drop_keep_probability(1.0), 1.0);
        assert_eq!(blast_protection_knockback_resistance(4), 0.6);
    }

    #[test]
    fn tnt_constants() {
        assert_eq!(TNT_POWER, 4.0);
        assert_eq!(TNT_FUSE, 80);
        assert_eq!(TNT_MINECART_POWER_BASE, 4.0);
        assert_eq!(TNT_MINECART_FUSE, 80);
        assert_eq!(TNT_MINECART_SPEED_CAP, 5.0);
    }

    #[test]
    fn cached_raycast_bit_exact_with_uncached_reference() {
        fn uncached_reference<G, F, B, D>(
            center: Vec3,
            radius: f32,
            calculator: &ExplosionDamageCalculator,
            mut get_block: G,
            mut get_fluid_resistance: F,
            is_in_world_bounds: B,
            is_destroyable: D,
            random: &mut mc_random::LegacyRandomSource,
        ) -> Vec<BlockPos>
        where
            G: FnMut(BlockPos) -> BlockState,
            F: FnMut(BlockPos) -> f32,
            B: Fn(BlockPos) -> bool,
            D: Fn(BlockState) -> bool,
        {
            let mut out = Vec::new();
            let mut seen = std::collections::HashSet::new();
            let is_air_and_empty = |s: BlockState, fluid: f32| s.is_air() && fluid == 0.0;
            for xx in 0..RAY_COUNT {
                for yy in 0..RAY_COUNT {
                    for zz in 0..RAY_COUNT {
                        if xx != 0 && xx != RAY_COUNT - 1 && yy != 0 && yy != RAY_COUNT - 1 && zz != 0 && zz != RAY_COUNT - 1 {
                            continue;
                        }
                        let mut xd = f64::from(xx as f32 / 15.0 * 2.0 - 1.0);
                        let mut yd = f64::from(yy as f32 / 15.0 * 2.0 - 1.0);
                        let mut zd = f64::from(zz as f32 / 15.0 * 2.0 - 1.0);
                        let d = (xd * xd + yd * yd + zd * zd).sqrt();
                        xd /= d;
                        yd /= d;
                        zd /= d;
                        let mut remaining = radius * (RAY_POWER_MIN + random.next_float() * RAY_POWER_RANGE);
                        let mut xp = center.x;
                        let mut yp = center.y;
                        let mut zp = center.z;
                        while remaining > 0.0 {
                            let pos = BlockPos::new(xp.floor() as i32, yp.floor() as i32, zp.floor() as i32);
                            if !is_in_world_bounds(pos) {
                                break;
                            }
                            let block = get_block(pos);
                            let fluid_res = get_fluid_resistance(pos);
                            let resistance = calculator.block_explosion_resistance(
                                pos,
                                block,
                                fluid_res,
                                is_air_and_empty(block, fluid_res),
                                || get_block(BlockPos::new(pos.x, pos.y + 1, pos.z)),
                            );
                            if let Some(r) = resistance {
                                remaining -= (r + RESISTANCE_BIAS) * 0.3;
                            }
                            if remaining > 0.0
                                && is_destroyable(block)
                                && calculator.should_block_explode(block, || get_block(BlockPos::new(pos.x, pos.y + 1, pos.z)))
                                && seen.insert(pos)
                            {
                                out.push(pos);
                            }
                            xp += xd * RAY_STEP;
                            yp += yd * RAY_STEP;
                            zp += zd * RAY_STEP;
                            remaining -= RAY_DECAY;
                        }
                    }
                }
            }
            mc_data::javahash::hash_set_order(&out)
        }

        let stone = stone_state();
        let dirt = mc_data::block::Block::from_name("minecraft:dirt").unwrap().default_state();
        let rail = mc_data::block::Block::from_name("minecraft:rail").unwrap().default_state();
        let world_fn = |pos: BlockPos| {
            if pos.y == 63 && pos.x == 0 && pos.z == 0 {
                rail
            } else if pos.y <= 62 {
                if (pos.x + pos.z) & 1 == 0 { stone } else { dirt }
            } else if pos.x >= 2 && pos.y <= 65 {
                stone
            } else {
                BlockState::AIR
            }
        };
        let fluid_fn = |pos: BlockPos| if pos.x == -2 && pos.y == 63 { 100.0 } else { 0.0 };

        for (radius, calc, seed) in [
            (4.0, DEFAULT_DAMAGE_CALCULATOR, 42i64),
            (6.0, DEFAULT_DAMAGE_CALCULATOR, 99i64),
            (10.0, DEFAULT_DAMAGE_CALCULATOR, 7i64), // exercises overflow beyond 24^3 window
            (4.0, TNT_MINECART_CALCULATOR, 123i64),
            (1.2, WIND_CHARGE_CALCULATOR, 55i64),
        ] {
            let center = Vec3::new(0.5, 63.5, 0.5);
            let mut r1 = mc_random::LegacyRandomSource::new(seed);
            let mut r2 = mc_random::LegacyRandomSource::new(seed);
            let fast = calculate_exploded_positions(center, radius, &calc, world_fn, fluid_fn, in_bounds, |_| true, &mut r1);
            let slow = uncached_reference(center, radius, &calc, world_fn, fluid_fn, in_bounds, |_| true, &mut r2);
            assert_eq!(fast, slow, "mismatch for radius={radius} seed={seed}");
        }
    }
}

/// Test helper — `stone` default state.
#[cfg(test)]
fn stone_state() -> BlockState {
    mc_data::block::Block::from_name("minecraft:stone")
        .unwrap()
        .default_state()
}

/// The pinned JDK 25 `HashSet<BlockPos>` order for 400 inserted positions (`crates/rules/tests/fixtures/java_hashset_order.txt`,
/// generated with `java.util.HashSet` and the `Vec3i.hashCode` formula; Vec3i).
#[cfg(test)]
mod jdk_order_tests {
    use super::*;

    fn parse(line: &str) -> BlockPos {
        let v: Vec<i32> = line.split(' ').map(|s| s.parse().expect("fixture int")).collect();
        BlockPos::new(v[0], v[1], v[2])
    }

    #[test]
    fn hash_set_order_matches_the_jdk_fixture() {
        let text = include_str!("../tests/fixtures/java_hashset_order.txt");
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some("in"));
        let mut insertion = Vec::new();
        for line in lines.by_ref() {
            if line == "out" {
                break;
            }
            insertion.push(parse(line));
        }
        let expected: Vec<BlockPos> = lines.map(parse).collect();
        assert_eq!(expected.len(), insertion.len(), "one iteration entry per insertion");
        assert_eq!(mc_data::javahash::hash_set_order(&insertion), expected);
    }

    #[test]
    fn shuffle_matches_util_shuffle_over_java_random() {
        let text = include_str!("../tests/fixtures/java_util_shuffle.txt");
        let mut lines = text.lines();
        while let Some(header) = lines.next() {
            let seed: i64 = header.strip_prefix("seed ").expect("seed header").parse().expect("seed");
            let expected: Vec<i32> = lines.by_ref().take(60).map(|l| l.parse().expect("fixture int")).collect();
            let mut list: Vec<i32> = (0..60).collect();
            shuffle(&mut list, &mut mc_random::LegacyRandomSource::new(seed));
            assert_eq!(list, expected, "seed {seed}");
        }
    }
}
