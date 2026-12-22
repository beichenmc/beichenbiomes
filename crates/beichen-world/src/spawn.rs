//! Entity spawn requests produced by block behaviors (falling blocks,
//! primed TNT, the infested-block silverfish). The host queues them via
//! [`LevelAccess::push_spawn_request`] and drains them in its tick — the
//! drain lives in `beichen_server` (`world::spawn::drain_spawn_requests`)
//! because it maps requests onto `gameplay::entities::spawn_entity` +
//! `EntData`, both host types.

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;

use crate::access::LevelAccess;

/// Block-originated entity spawn, mirroring `Level.addFreshEntity` call
/// sites inside block code (`FallingBlockEntity.fall`, `TntBlock.prime`).
#[derive(Debug, Clone)]
pub enum EntitySpawnRequest {
    /// `FallingBlockEntity.fall(level, pos, state)` (`FallingBlockEntity
    ///  Java`): `state` is already de-waterlogged; the block cell was
    /// cleared to its fluid legacy. `hurt_entities`/`fall_damage_per_dist`
    /// `/max_damage` are the `hurtsEntities`/`fallDamagePerDistance`
    /// `/damageMax` entity fields — set by
    /// `setHurtsEntities(damagePerDistance, damageMax)` (anvil
    /// `AnvilBlock`, speleothem vein tip
    /// `SpeleothemBlock`).
    FallingBlock {
        pos: BlockPos,
        state: BlockState,
        fall_damage_per_dist: f32,
        max_damage: i32,
        hurt_entities: bool,
        /// `FallingBlockEntity.cancelDrop` (`disableDrop()`): the
        /// landing breaks the block instead of placing it or dropping it.
        cancel_drop: bool,
    },
    /// `TntBlock.prime(level, pos, source)`: default fuse 80 ticks
    /// (`PrimedTnt` constructor default).
    PrimedTnt { pos: BlockPos, fuse: i32, igniter: Option<i32>, vel: Vec3 },
    /// `InfestedBlock.spawnInfestation` (`InfestedBlock`): the
    /// silverfish a broken infested block leaves behind —
    /// `EntityTypes.SILVERFISH.create(level, EntitySpawnReason.TRIGGERED)`,
    /// `snapTo(x + 0.5, y, z + 0.5, 0, 0)`, `addFreshEntity`
    /// (`spawnAnim()` is a client cue). The host's drain fires the
    /// `CreatureSpawnEvent` seam with CraftBukkit's
    /// `SpawnReason.SILVERFISH_BLOCK` name.
    InfestedSilverfish { pos: BlockPos },
    /// `ItemEntity(level, x, y, z, stack)` + `setDefaultPickUpDelay()` at an
    /// exact position (`JukeboxBlockEntity.popOutTheItem`,
    /// `JukeboxBlockEntity`) — no `popResource` scatter; the
    /// caller computes any jitter.
    ItemEntity { pos: Vec3, vel: Vec3, stack: ItemStack },
    /// `SnifferEggBlock.tick`'s completed hatch (`SnifferEggBlock`):
    /// `EntityTypes.SNIFFER.create(level, EntitySpawnReason.BREEDING)` +
    /// `setBaby(true)` + `snapTo(atCenterOf(pos), yaw, 0)` +
    /// `addFreshEntity`. `yaw` is the `Mth.wrapDegrees(level.getRandom()
    /// .nextFloat() * 360)` the caller drew; the host spawns at the cell
    /// centre with the baby age (`Sniffer.BABY_START_AGE`).
    SnifferHatch { pos: BlockPos, yaw: f32 },
    /// `TurtleEggBlock.randomTick`'s hatch (`TurtleEggBlock`):
    /// one `EntityTypes.TURTLE` per egg, `setAge(-24000)`, `setHomePos(pos)`
    /// and `snapTo(x + 0.3 + i * 0.2, y, z + 0.3, 0, 0)` with `i` the egg
    /// index. The host spawns each at that exact position.
    TurtleHatch { pos: BlockPos, index: i32 },
    /// `FrogspawnBlock.spawnTadpoles` (`FrogspawnBlock`): one
    /// `EntityTypes.TADPOLE` with `setPersistenceRequired()`, at
    /// `x + offset, y - 0.5, z + offset` with the two `Mth.clamp(nextDouble,
    /// 0.2, 0.8)` offsets and a `nextInt(1, 361)` yaw drawn by the caller.
    TadpoleHatch { pos: BlockPos, x_offset: f64, z_offset: f64, yaw: i32 },
    /// `NetherPortalBlock.randomTick` (`NetherPortalBlock`): a zombified piglin at
    /// `pos` (the cell above the portal's support), then `setPortalCooldown()` on it and on its
    /// vehicle. The roll and the support check ran at the tick; the host applies
    /// `anyPlayerCloseEnoughForSpawning(pos)` before the spawn.
    NetherPortalPiglin { pos: BlockPos },
    /// `DriedGhastBlock.spawnGhastling` (`DriedGhastBlock`): the
    /// baby happy ghast at the cell's bottom centre, facing the block's yaw.
    GhastlingHatch { pos: BlockPos, yaw: f32 },
}

/// Queue a falling-block spawn (block code side; drained in tick) — anvils
/// carry crush damage (`hurt_entities = true`, `(2.0, 40)`), while sand,
/// gravel, concrete powder, dragon eggs, and suspicious blocks deal no damage.
pub fn request_falling_block(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let (hurt_entities, damage) = crate::blocks::falling::falling_damage_for(state.block());
    request_falling_block_params(server, pos, state, hurt_entities, damage, false);
}

/// [`request_falling_block`] with explicit `hurtsEntities`/
/// `fallDamagePerDistance`/`damageMax` entity fields
/// (`FallingBlockEntity`): the speleothem vein tip's
/// `setHurtsEntities(1.0F * size, 40)` (`SpeleothemBlock`)
/// and its shaft cells' vanilla default (`hurtsEntities = false`).
pub fn request_falling_block_params(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
    hurt_entities: bool,
    damage: (f32, i32),
    cancel_drop: bool,
) {
    server.push_spawn_request(EntitySpawnRequest::FallingBlock {
        pos,
        state,
        fall_damage_per_dist: damage.0,
        max_damage: damage.1,
        hurt_entities,
        cancel_drop,
    });
}

/// The `PrimedTnt` constructor's launch velocity (`PrimedTnt`): one `level.random` double for the angle.
fn primed_tnt_launch_velocity(server: &mut impl LevelAccess) -> Vec3 {
    let rot = server.world_ticks_mut().random.next_double() * f64::from(std::f32::consts::TAU);
    Vec3 {
        x: -rot.sin() * 0.02,
        y: f64::from(0.2_f32),
        z: -rot.cos() * 0.02,
    }
}

/// Queue a primed-TNT spawn. `PrimedTnt(level, x, y, z, owner)` draws its
/// launch angle from `level.random` and gives the entity the matching velocity
/// (`PrimedTnt`).
pub fn request_primed_tnt(server: &mut impl LevelAccess, pos: BlockPos, fuse: i32, igniter: Option<i32>) {
    let vel = primed_tnt_launch_velocity(server);
    server.push_spawn_request(EntitySpawnRequest::PrimedTnt { pos, fuse, igniter, vel });
}

/// `TntBlock.wasExploded` (`TntBlock`): the destroyed TNT block becomes a `PrimedTnt` at its bottom
/// centre, with `setFuse(PrimedTnt.getRandomShortFuse(80, level.getRandom()))` (`PrimedTnt`,
/// `nextInt(20) + 10`) drawn after the constructor's launch angle. No sound and no game event, unlike `prime`.
pub fn request_primed_tnt_short_fuse(server: &mut impl LevelAccess, pos: BlockPos, igniter: Option<i32>) {
    let vel = primed_tnt_launch_velocity(server);
    let random = &mut server.world_ticks_mut().random;
    let fuse = random.next_int_bound(80 / 4) + 80 / 8;
    server.push_spawn_request(EntitySpawnRequest::PrimedTnt { pos, fuse, igniter, vel });
}

/// Queue an exact-position item spawn (no `popResource` scatter).
pub fn request_item_entity(server: &mut impl LevelAccess, pos: Vec3, vel: Vec3, stack: ItemStack) {
    server.push_spawn_request(EntitySpawnRequest::ItemEntity { pos, vel, stack });
}
