//! Analog output: `BlockBehaviour.hasAnalogOutputSignal` / `getAnalogOutputSignal`
//! (`BlockBehaviour`) for the blocks that answer, and the comparator's read of
//! them (`ComparatorBlock.getInputSignal`, `ComparatorBlock`).
//!
//! Covered: cakes (`CakeBlock`), candle cakes (`CandleCakeBlock`), end
//! portal frames (`EndPortalFrameBlock`), composters (`ComposterBlock`), cauldrons
//! (`LayeredCauldronBlock`, `LavaCauldronBlock`), jukeboxes
//! (`JukeboxBlock`), chiseled bookshelves (`ChiseledBookShelfBlock`),
//! shelves (`ShelfBlock`), copper golem statues (`CopperGolemStatueBlock`),
//! and the item containers that `AbstractContainerMenu.getRedstoneSignalFromContainer`
//! reads (`AbstractContainerMenu`): chests (single and paired), barrels, shulker
//! boxes, hoppers, droppers and dispensers, the furnace family and brewing stands, and lecterns
//! (`LecternBlock`).
//!
//! Not covered: blocks with no `getAnalogOutputSignal` override. Every block that
//! answers does so here, including all eight copper bulb variants (`CopperBulbBlock`
//! is the base class of `WeatheringCopperBulbBlock`, so the oxidation and waxed
//! bulbs answer too).

use super::connect::offset;
use super::{dir, misc, prop};
use crate::access::{LevelAccess, ShapeContext};
use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_protocol::item::ItemStack;

/// The item slots a container BE holds, by block name (the `Container.getContainerSize()`
/// of each block entity class). `None` for blocks that are not item containers.
pub fn container_size(name: &str) -> Option<usize> {
    if misc::is_chest_family(name) || crate::shulker::is_shulker_box(name) || name == "minecraft:barrel" {
        Some(27)
    } else if name == "minecraft:hopper" || name == "minecraft:brewing_stand" {
        Some(5)
    } else if name == "minecraft:dispenser" || name == "minecraft:dropper" {
        Some(9)
    } else if matches!(name, "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker") {
        Some(3)
    } else {
        None
    }
}

/// `BlockBehaviour.hasAnalogOutputSignal` for the covered blocks.
pub fn has_analog_output(state: BlockState) -> bool {
    let name = state.block().name();
    matches!(
        name,
        "minecraft:cake"
            | "minecraft:end_portal_frame"
            | "minecraft:composter"
            | "minecraft:cauldron"
            | "minecraft:water_cauldron"
            | "minecraft:lava_cauldron"
            | "minecraft:powder_snow_cauldron"
            | "minecraft:jukebox"
            | "minecraft:chiseled_bookshelf"
            | "minecraft:copper_golem_statue"
            | "minecraft:beehive"
            | "minecraft:bee_nest"
            | "minecraft:respawn_anchor"
            | "minecraft:decorated_pot"
            | "minecraft:lectern"
            | "minecraft:crafter"
            | "minecraft:command_block"
            | "minecraft:chain_command_block"
            | "minecraft:repeating_command_block"
            | "minecraft:sculk_sensor"
            | "minecraft:calibrated_sculk_sensor"
            | "minecraft:creaking_heart"
            | "minecraft:detector_rail"
    ) || name.ends_with("candle_cake")
        || name.ends_with("copper_bulb")
        || crate::shelf::is_shelf(name)
        || super::copper_golem_statue::is_statue(name)
        || container_size(name).is_some()
}

/// `AbstractContainerMenu.getRedstoneSignalFromContainer` (`AbstractContainerMenu`)
/// over `items` (`container.getContainerSize()` slots): the fraction of each slot's capacity
/// (`count / getMaxStackSize(stack)`), averaged over the container, then `Mth.lerpDiscrete(…, 0, 15)`.
pub fn redstone_signal_from_items(items: &[ItemStack]) -> i32 {
    if items.is_empty() {
        return 0;
    }
    let mut total = 0.0_f32;
    for stack in items {
        if !stack.is_empty() {
            total += stack.count as f32 / crate::list_container::stack_max_stack_size(stack) as f32;
        }
    }
    total /= items.len() as f32;
    // `Mth.lerpDiscrete(alpha, 0, 15)` = `0 + floor(alpha * 14) + (alpha > 0 ? 1 : 0)`.
    (total * 14.0).floor() as i32 + i32::from(total > 0.0)
}

/// Narrow read-only view of [`LevelAccess`] used by [`analog_output_dyn`] so `analog_output`
/// compiles once inside `libbeichen_world.rlib` while keeping `S: LevelAccess + ?Sized`.
trait AnalogAccess {
    fn world(&self) -> &crate::state::World;
    fn get_block(&self, pos: BlockPos) -> BlockState;
    fn cat_sitting_on_chest(&self, pos: BlockPos) -> bool;
    fn entity_eid_by_uuid(&self, uuid: uuid::Uuid) -> Option<crate::update::EntityId>;
    fn entity_pos(&self, eid: crate::update::EntityId) -> Option<mc_data::math::Vec3>;
    fn container_minecart_signal_at(&self, pos: BlockPos) -> Option<i32>;
}

struct AnalogRef<'a, S: LevelAccess + ?Sized>(&'a S);

impl<S: LevelAccess + ?Sized> AnalogAccess for AnalogRef<'_, S> {
    #[inline(always)]
    fn world(&self) -> &crate::state::World {
        self.0.world()
    }
    #[inline(always)]
    fn get_block(&self, pos: BlockPos) -> BlockState {
        self.0.get_block(pos)
    }
    #[inline(always)]
    fn cat_sitting_on_chest(&self, pos: BlockPos) -> bool {
        self.0.cat_sitting_on_chest(pos)
    }
    #[inline(always)]
    fn entity_eid_by_uuid(&self, uuid: uuid::Uuid) -> Option<crate::update::EntityId> {
        self.0.entity_eid_by_uuid(uuid)
    }
    #[inline(always)]
    fn entity_pos(&self, eid: crate::update::EntityId) -> Option<mc_data::math::Vec3> {
        self.0.entity_pos(eid)
    }
    #[inline(always)]
    fn container_minecart_signal_at(&self, pos: BlockPos) -> Option<i32> {
        self.0.container_minecart_signal_at(pos)
    }
}

/// `ChestBlock.isChestBlockedAt` (`ChestBlock`): a redstone conductor above the chest, or a cat sitting
/// in the cell above it (`isCatSittingOnChest`).
fn chest_blocked(server: &dyn AnalogAccess, pos: BlockPos) -> bool {
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    server.get_block(above).physics().is_redstone_conductor || server.cat_sitting_on_chest(pos)
}

/// The items of the block entity at `pos`, `size` slots (empty when there is none). A live furnace
/// and brewing stand are read from their runtime state: their compounds are written at save and
/// unload, not every tick, so the stored compound lags a cook or a brew.
fn items_at(server: &dyn AnalogAccess, pos: BlockPos, size: usize) -> Vec<ItemStack> {
    if let Some(stand) = server.world().brewing_stand(pos) {
        return stand.items.to_vec();
    }
    if let Some(furnace) = server.world().furnace(pos) {
        return furnace.items.to_vec();
    }
    match server.world().block_entity(pos) {
        Some(be) => crate::items_nbt::items_from_be(be, size),
        None => vec![crate::items_nbt::empty_stack(); size],
    }
}

/// `BlockBehaviour.getAnalogOutputSignal` for the covered blocks; `direction` is the face the
/// comparator reads from (`Direction`, used by the shelf).
#[inline(always)]
pub fn analog_output<S: LevelAccess + ?Sized>(server: &S, pos: BlockPos, state: BlockState, direction: u8) -> i32 {
    analog_output_dyn(&AnalogRef(server), pos, state, direction)
}

#[inline(never)]
fn analog_output_dyn(server: &dyn AnalogAccess, pos: BlockPos, state: BlockState, direction: u8) -> i32 {
    let name = state.block().name();
    if let Some(size) = container_size(name) {
        return container_output(server, pos, state, name, size);
    }
    match name {
        // `CakeBlock.getOutputSignal(bites)` = `2 * (7 - bites)` (`CakeBlock`).
        "minecraft:cake" => {
            let bites = prop(state, "bites").and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
            2 * (7 - bites)
        }
        // `CandleCakeBlock.getAnalogOutputSignal` = `CakeBlock.FULL_CAKE_SIGNAL`.
        _ if name.ends_with("candle_cake") => 14,
        // `EndPortalFrameBlock`.
        "minecraft:end_portal_frame" => {
            if prop(state, "eye") == Some("true") {
                15
            } else {
                0
            }
        }
        // `ComposterBlock.getAnalogOutputSignal` returns the LEVEL property.
        "minecraft:composter" => misc::composter_level(state) as i32,
        // `LayeredCauldronBlock`: the LEVEL. Lava is a constant 3
        // (`LavaCauldronBlock`); the empty cauldron keeps the default 0.
        "minecraft:water_cauldron" | "minecraft:powder_snow_cauldron" => {
            prop(state, "level").and_then(|v| v.parse::<i32>().ok()).unwrap_or(0)
        }
        "minecraft:lava_cauldron" => 3,
        // `LecternBlock.getAnalogOutputSignal` (`LecternBlock`): the page's signal while
        // the state says a book is in and the block entity holds one.
        "minecraft:lectern" => {
            if prop(state, "has_book") == Some("true") {
                server.world().lectern(pos).map_or(0, crate::lectern::redstone_signal)
            } else {
                0
            }
        }
        // `JukeboxBlock`: `JukeboxBlockEntity.getComparatorOutput()` (the record's
        // `JukeboxSong.comparatorOutput`, `JukeboxSong`).
        "minecraft:jukebox" => server
            .world()
            .jukebox(pos)
            .filter(|j| !j.item.is_empty())
            .and_then(|j| crate::jukebox::song_of_item(j.item.item))
            .and_then(|song| crate::jukebox::song(&song))
            .map_or(0, |song| song.comparator_output),
        // `CopperBulbBlock.getAnalogOutputSignal` (`CopperBulbBlock`): 15 while lit.
        // Every variant answers: `WeatheringCopperBulbBlock extends CopperBulbBlock`.
        _ if name.ends_with("copper_bulb") => {
            if prop(state, "lit") == Some("true") {
                15
            } else {
                0
            }
        }
        // `BeehiveBlock.getAnalogOutputSignal` (`BeehiveBlock`): the honey level.
        "minecraft:beehive" | "minecraft:bee_nest" => {
            prop(state, "honey_level").and_then(|v| v.parse::<i32>().ok()).unwrap_or(0)
        }
        // `RespawnAnchorBlock.getScaledChargeLevel(state, 15)` (`RespawnAnchorBlock`):
        // `floor(charges / 4.0F * 15)`.
        "minecraft:respawn_anchor" => {
            let charges = prop(state, "charges").and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
            ((charges as f32) / 4.0 * 15.0).floor() as i32
        }
        // `DecoratedPotBlock.getAnalogOutputSignal`: `getRedstoneSignalFromBlockEntity`
        // over the pot's one-slot container.
        "minecraft:decorated_pot" => server
            .world()
            .decorated_pot(pos)
            .map_or(0, |p| redstone_signal_from_items(std::slice::from_ref(&p.item()))),
        // `CrafterBlockEntity.getRedstoneSignal` (`CrafterBlockEntity`): the filled
        // or disabled slots, counted.
        "minecraft:crafter" => match server.world().block_entity(pos) {
            Some(be) => {
                let items = crate::items_nbt::items_from_be(be, 9);
                let disabled = crate::items_nbt::crafter_disabled_slots(be);
                (0..9).filter(|&i| !items[i].is_empty() || disabled[i]).count() as i32
            }
            None => 0,
        },
        // `CommandBlock.getAnalogOutputSignal` (`CommandBlock`): the last success count.
        "minecraft:command_block" | "minecraft:chain_command_block" | "minecraft:repeating_command_block" => {
            server.world().command_block(pos).map_or(0, |c| c.success_count)
        }
        // `SculkSensorBlock.getAnalogOutputSignal` (`SculkSensorBlock`): the last
        // vibration frequency while ACTIVE, else 0.
        "minecraft:sculk_sensor" | "minecraft:calibrated_sculk_sensor" => {
            if prop(state, "sculk_sensor_phase") != Some("active") {
                return 0;
            }
            server.world().sculk_sensor(pos).map_or(0, |s| i32::from(s.last_vibration_frequency))
        }
        // `CreakingHeartBlock.getAnalogOutputSignal` (`CreakingHeartBlock`): 0 when
        // uprooted, else the heart's `computeAnalogOutputSignal` (`creaking_heart.rs`).
        "minecraft:creaking_heart" => {
            if prop(state, "creaking_heart_state") == Some("uprooted") {
                return 0;
            }
            let protector = server
                .world()
                .creaking_heart(pos)
                .and_then(|h| h.creaking)
                .and_then(|u| server.entity_eid_by_uuid(u))
                .and_then(|eid| server.entity_pos(eid));
            server.world().creaking_heart(pos).map_or(0, |h| h.compute_analog_output_signal(pos, protector))
        }
        // `DetectorRailBlock.getAnalogOutputSignal` (`DetectorRailBlock`): a powered rail
        // reads the container minecart on it (`container_minecart_signal_at`).
        "minecraft:detector_rail" => {
            if prop(state, "powered") != Some("true") {
                return 0;
            }
            server.container_minecart_signal_at(pos).unwrap_or(0)
        }
        // `ChiseledBookShelfBlock.getAnalogOutputSignal`: the last slot touched + 1.
        "minecraft:chiseled_bookshelf" => server
            .world()
            .chiseled_bookshelf(pos)
            .map_or(0, |b| b.last_interacted_slot() + 1),
        // `CopperGolemStatueBlock`: the pose's ordinal + 1 (STANDING, SITTING,
        // RUNNING, STAR).
        _ if super::copper_golem_statue::is_statue(name) => match prop(state, "copper_golem_pose") {
            Some("sitting") => 2,
            Some("running") => 3,
            Some("star") => 4,
            _ => 1,
        },
        // `ShelfBlock.getAnalogOutputSignal`: only from the back face
        // (`direction == facing.opposite()`); bit n set when slot n holds an item.
        _ if crate::shelf::is_shelf(name) => {
            let facing = prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH);
            if direction != dir::opposite(facing) {
                return 0;
            }
            let Some(shelf) = server.world().shelf_entity(pos) else { return 0 };
            (0..3).fold(0, |acc, slot| acc | (i32::from(shelf.slot_filled(slot)) << slot))
        }
        _ => 0,
    }
}

/// The container path: `ChestBlock.getContainer(…, false)` (`ChestBlock`) for the
/// chests (a paired chest is the two halves together, 54 slots), else the block entity's items.
fn container_output(server: &dyn AnalogAccess, pos: BlockPos, state: BlockState, name: &str, size: usize) -> i32 {
    if misc::is_chest_family(name) {
        if chest_blocked(server, pos) {
            return 0;
        }
        let paired = matches!(prop(state, "type"), Some("left") | Some("right"));
        if paired {
            let partner = offset(pos, misc::chest_connected_dir(state));
            if chest_blocked(server, partner) {
                return 0;
            }
            let mut items = items_at(server, pos, size);
            items.extend(items_at(server, partner, size));
            return redstone_signal_from_items(&items);
        }
    }
    redstone_signal_from_items(&items_at(server, pos, size))
}

/// `ComparatorBlock.getInputSignal` (`ComparatorBlock`) with the base input
/// (`DiodeBlock.getInputSignal`) already in `base`: an analog block the comparator faces
/// wins outright. Otherwise, when the base input is below 15 and the face is a redstone
/// conductor, the cell behind it may supply the reading: an item frame facing the comparator,
/// or an analog block. The larger of the two wins.
pub fn comparator_input<W: ShapeContext + ?Sized>(world: &W, pos: BlockPos, facing: u8, base: i32) -> i32 {
    let target = offset(pos, facing);
    let target_state = world.get_block(target);
    if world.has_analog_output(target_state) {
        return world.analog_output_at(target, target_state, dir::opposite(facing));
    }
    if base < 15 && target_state.physics().is_redstone_conductor {
        let behind = offset(target, facing);
        let behind_state = world.get_block(behind);
        let frame = world.frame_analog_in_cell(behind, facing);
        let block = world
            .has_analog_output(behind_state)
            .then(|| world.analog_output_at(behind, behind_state, dir::opposite(facing)));
        let best = match (frame, block) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        if let Some(v) = best {
            return v;
        }
    }
    base
}
