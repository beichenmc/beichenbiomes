//! Nether portal block/frame/forcement ports:
//!
//! - [`shape`] — `PortalShape` +
//!   `BlockUtil.getLargestRectangleAround` (frame detection, portal-block
//!   creation, the relative-entry-position and collision-free-placement
//!   helpers).
//! - [`forcer`] — `PortalForcer`,
//!   querying the per-level persisted POI store ([`crate::poi::PoiManager`]).
//! - [`exit`] — `NetherPortalBlock.getPortalDestination`'s exit side: the approximate
//!   exit, the exit rectangle, the arrival point and `findCollisionFreePosition`.
//!
//! Both are pure over the [`crate::access::LevelAccess`] seam (or a plain
//! block getter), so the host owns the teleport itself.

pub mod forcer;
pub mod shape;
pub mod exit;

use mc_data::block::BlockState;
use mc_data::math::BlockPos;

use crate::access::LevelAccess;
use crate::update::flags;
use shape::{Axis, PortalShape};

/// `EndPlatformFeature.createEndPlatform` (`EndPlatformFeature`):
/// vanilla loops `dy = -1..3` around `origin`, writing obsidian at
/// `dy == -1` and air above, replacing anything not already that block. The
/// origin is `END_SPAWN_POINT.below()` = (100, 49, 0): obsidian at y=48, a
/// 3-high air pocket at y=49..51, spanning x 98..102 / z -2..2.
/// `drop_resources` = `destroyBlock(pos, true, null)` — the platform
/// creation from `ServerLevel.END_SPAWN_POINT` passes true.
pub fn create_end_platform(server: &mut impl LevelAccess, origin: BlockPos, drop_resources: bool) {
    let obsidian = mc_data::block::Block::from_name("minecraft:obsidian")
        .expect("obsidian registered")
        .default_state();
    for dz in -2i32..=2 {
        for dx in -2i32..=2 {
            for dy in -1i32..3 {
                let pos = BlockPos::new(origin.x + dx, origin.y + dy, origin.z + dz);
                let want = if dy == -1 { obsidian } else { BlockState::AIR };
                if server.get_block(pos).block() == want.block() {
                    continue;
                }
                if drop_resources {
                    server.destroy_block(pos, true, None);
                }
                server.set_block(pos, want, 3);
            }
        }
    }
}

/// Whether placing fire at `pos` would ignite a valid empty Nether portal frame.
/// Used by flint-and-steel / fire-charge / dispenser placement so inner obsidian
/// wall faces (where normal fire cannot survive on its own) still light portals.
pub fn can_light_portal(server: &impl LevelAccess, pos: BlockPos) -> bool {
    if !server.dimension_spec().in_portal_dimension {
        return false;
    }
    let world = server.world();
    let has_frame_neighbor = crate::blocks::dir::ALL
        .iter()
        .any(|&d| shape::is_frame(world.block_state(shape::relative(pos, d))));
    if !has_frame_neighbor {
        return false;
    }
    PortalShape::find_empty(&|p| world.block_state(p), server.min_y(), pos, Axis::X).is_some()
}

/// Fire-placement portal branch: in any level with an overworld or nether
/// dimension type (including custom worlds like `pve_overworld`), a freshly
/// placed fire tries to complete a nether portal frame around itself and, on
/// success, fills the interior with `UPDATE_CLIENTS | UPDATE_KNOWN_SHAPE`.
/// Returns true when a portal was lit so the caller skips the `canSurvive`
/// removal branch.
pub fn try_light_portal(server: &mut impl LevelAccess, pos: BlockPos) -> bool {
    if !server.dimension_spec().in_portal_dimension {
        return false;
    }
    let min_y = server.min_y();
    let shape = {
        let world = server.world();
        PortalShape::find_empty(&|p| world.block_state(p), min_y, pos, Axis::X)
    };
    let Some(shape) = shape else { return false };
    // `PortalCreateEvent` (CraftBukkit patch on `PortalShape.createPortalBlocks`):
    // emit ONLY once a complete, valid obsidian frame is found (never on stray fire).
    if !server.portal_create_allowed(pos, "fire") {
        return false;
    }
    // Collect first: the writes go through the host's mutation pipeline
    // (`Level.setBlock` with flag 18), which must not borrow the read half.
    let mut writes: Vec<(BlockPos, BlockState)> = Vec::new();
    shape.create_portal_blocks(&mut |p, s| writes.push((p, s)));
    for (p, s) in writes {
        server.set_block(p, s, flags::UPDATE_CLIENTS | flags::UPDATE_KNOWN_SHAPE);
    }
    true
}

/// `NetherPortalBlock.randomTick` (`NetherPortalBlock`). With monsters spawning, a
/// non-peaceful difficulty, `NETHER_PORTAL_SPAWNS_PIGLINS` at the portal (the overworld and its
/// caves set it, `DimensionTypes`), and `random.nextInt(2000) < difficulty`, the portal
/// column is walked down to its support, and a zombified piglin is requested at the cell above
/// the support where the support is a valid spawn. The host applies `anyPlayerCloseEnoughForSpawning`
/// and spawns it (`EntitySpawnRequest::NetherPortalPiglin`). Vanilla rolls before its player check
/// too, and the walk-down and the support check draw no random numbers, so the order is kept.
pub fn nether_portal_random_tick(server: &mut impl LevelAccess, pos: BlockPos, _state: BlockState) {
    // `level.isSpawningMonsters()` (`ServerLevel`): `spawn_mobs` and `spawn_monsters`.
    // The port's rule table has no `spawn_monsters` (vanilla's default is true), so only
    // `spawn_mobs` is read.
    if server.gamerule_int(crate::gamerules::rules::SPAWN_MOBS) == 0 {
        return;
    }
    let difficulty = crate::fire::difficulty_id(server);
    if difficulty == 0 {
        return;
    }
    let biome = server.world().biome_at(pos).and_then(mc_world::biome_name).unwrap_or("minecraft:plains");
    let dimension = server.dimension_name();
    if !crate::environment::positional_bool(&dimension, biome, "nether_portal_spawns_piglin", false) {
        return;
    }
    let mut rng = server.world_ticks().random;
    let roll = rng.next_int_bound(2000);
    server.world_ticks_mut().random = rng;
    if roll >= difficulty {
        return;
    }
    // `while (level.getBlockState(pos).is(this)) pos = pos.below();`
    let mut support = pos;
    while server.get_block(support).block().name() == "minecraft:nether_portal" {
        support = BlockPos::new(support.x, support.y - 1, support.z);
    }
    if !zombified_piglin_can_spawn_on(server, support) {
        return;
    }
    let spawn_at = BlockPos::new(support.x, support.y + 1, support.z);
    server.push_spawn_request(crate::spawn::EntitySpawnRequest::NetherPortalPiglin { pos: spawn_at });
}

/// `Direction.UP` in the port's direction index (`fire.rs` steps `1` above).
const UP: u8 = 1;

/// The `Blocks` `isValidSpawn` overrides the port models, by block name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ValidSpawn {
    /// `Blocks::never`: no mob spawns on it.
    Never,
    /// `Blocks::always`.
    Always,
    /// The `ocelotOrParrot`, polar-bear and fire-immune predicates: each rejects a zombified piglin.
    OnlyOtherTypes,
}

/// The overrides by name. Copper trapdoors and copper grates are registered through
/// `WeatheringCopperCollection`, so every oxidation stage and its waxed form share the rule.
fn valid_spawn_override(name: &str) -> Option<ValidSpawn> {
    let bare = name.strip_prefix("minecraft:").unwrap_or(name);
    Some(match bare {
        "bedrock" | "glass" | "tinted_glass" | "moving_piston" | "repeater" | "barrier" | "chorus_flower" | "scaffolding" => {
            ValidSpawn::Never
        }
        b if b.ends_with("_trapdoor") || b.ends_with("copper_grate") => ValidSpawn::Never,
        "soul_sand" | "carved_pumpkin" | "jack_o_lantern" | "redstone_lamp" | "mud" => ValidSpawn::Always,
        "cherry_leaves" | "pale_oak_leaves" | "firefly_bush" | "ice" | "frosted_ice" | "magma_block" => {
            ValidSpawn::OnlyOtherTypes
        }
        _ => return None,
    })
}

/// `BlockState.isValidSpawn(level, pos, ZOMBIFIED_PIGLIN)` (`BlockBehaviour`): the
/// block's predicate, else the default `isFaceSturdy(UP) && lightEmission < 14`
/// (`BlockBehaviour`).
fn zombified_piglin_can_spawn_on(server: &impl LevelAccess, pos: BlockPos) -> bool {
    let state = server.get_block(pos);
    match valid_spawn_override(state.block().name()) {
        Some(ValidSpawn::Always) => true,
        Some(_) => false,
        None => crate::blocks::sturdy(server, pos, UP) && state.physics().light_emission < 14,
    }
}

#[cfg(test)]
mod piglin_tests {
    use super::*;

    /// The override names match `Blocks`: a copper trapdoor of any stage, the wood and iron
    /// trapdoors, and the copper grates are `Never`; the soul sand family is `Always`.
    #[test]
    fn the_block_overrides_name_the_blocks_vanilla_sets() {
        assert_eq!(valid_spawn_override("minecraft:bedrock"), Some(ValidSpawn::Never));
        assert_eq!(valid_spawn_override("minecraft:waxed_oxidized_copper_trapdoor"), Some(ValidSpawn::Never));
        assert_eq!(valid_spawn_override("minecraft:exposed_copper_grate"), Some(ValidSpawn::Never));
        assert_eq!(valid_spawn_override("minecraft:oak_trapdoor"), Some(ValidSpawn::Never));
        assert_eq!(valid_spawn_override("minecraft:jack_o_lantern"), Some(ValidSpawn::Always));
        assert_eq!(valid_spawn_override("minecraft:ice"), Some(ValidSpawn::OnlyOtherTypes));
        assert_eq!(valid_spawn_override("minecraft:stone"), None);
    }
}

#[cfg(test)]
mod piglin_attribute_tests {
    use crate::environment::positional_bool;

    /// `NETHER_PORTAL_SPAWNS_PIGLINS` (`DimensionTypes`): the overworld and its caves set it
    /// true; the nether, unset, takes the registered default false (`EnvironmentAttributes`).
    #[test]
    fn only_the_overworld_and_its_caves_spawn_piglins_from_portals() {
        assert!(positional_bool("minecraft:overworld", "minecraft:plains", "nether_portal_spawns_piglin", false));
        assert!(positional_bool("minecraft:overworld_caves", "minecraft:plains", "nether_portal_spawns_piglin", false));
        assert!(!positional_bool("minecraft:the_nether", "minecraft:nether_wastes", "nether_portal_spawns_piglin", false));
        assert!(!positional_bool("minecraft:the_end", "minecraft:the_end", "nether_portal_spawns_piglin", false));
    }
}
