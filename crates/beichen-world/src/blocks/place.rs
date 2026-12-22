//! BlockItem placement helpers that sit on top of [`super::state_for_placement`].
//!
//! Vanilla anchors:
//! - `BlockItem.place` / `getPlacementState` / `canPlace` / `placeBlock`
//!   (`BlockItem`)
//! - `BlockPlaceContext` replace-clicked (`BlockPlaceContext`)
//! - `BlockBehaviour.canBeReplaced` (`BlockBehaviour`) plus
//!   `SlabBlock` / `SnowLayerBlock` overrides
//! - `StandingAndWallBlockItem.getPlacementState` (`StandingAndWallBlockItem`)
//! - `DoorBlock`/`BedBlock`/`DoublePlantBlock.setPlacedBy`

use super::connect::offset;
use super::dir;
use super::{at, can_survive_state, prop, set, state_for_placement, PlaceContext};
use super::misc::is_candle_block;
use crate::access::LevelAccess;
use crate::update::flags;
use mc_data::block::{Block, BlockState};
use mc_data::item::Item;
use mc_data::math::BlockPos;

/// Vanilla `BlockBehaviour.canBeReplaced(state, ctx)` + slab/snow/candle
/// overrides.
///
/// Default (`BlockBehaviour`): `state.replaceable && (empty
/// hand || item is not this block's item)`. Slab (`SlabBlock`),
/// snow (`SnowLayerBlock`) and candle
/// (`CandleBlock`) replace that.
pub fn can_be_replaced(
    state: BlockState,
    item: Item,
    replacing_clicked: bool,
    clicked_face: u8,
    click_y_frac: f64,
    secondary_use: bool,
) -> bool {
    if state.is_air() {
        return true;
    }
    let name = state.block().name();
    // Start the scaffolding walk on the clicked scaffold. A blocked cell in
    // the clicked direction need not block the actual (e.g. upward) walk.
    if name == "minecraft:scaffolding" {
        return state.block().item() == Some(item);
    }
    // `MultifaceBlock.canBeReplaced` (`MultifaceBlock`): another item
    // replaces it, or the same item while a face is still free.
    if crate::multiface::is_multiface(name) && crate::multiface::can_be_replaced(state, item) {
        return true;
    }
    if name == "minecraft:snow" {
        let layers: u32 = prop(state, "layers")
            .and_then(|v| v.parse().ok())
            .unwrap_or(1);
        if state.block().item() != Some(item) || layers >= 8 {
            return layers == 1;
        }
        return if replacing_clicked {
            clicked_face == dir::UP
        } else {
            true
        };
    }
    if state.block().is_in_tag("minecraft:slabs") {
        let ty = prop(state, "type").unwrap_or("bottom");
        if ty == "double" || state.block().item() != Some(item) {
            return false;
        }
        if !replacing_clicked {
            return true;
        }
        let above = click_y_frac > 0.5;
        return if ty == "bottom" {
            clicked_face == dir::UP || (above && dir::axis(clicked_face) != "y")
        } else {
            clicked_face == dir::DOWN || (!above && dir::axis(clicked_face) != "y")
        };
    }
    // `CandleBlock.canBeReplaced` (`CandleBlock`): the same
    // candle item stacks onto a candle below 4 — `state.cycle(CANDLES)` in
    // `getStateForPlacement` — but never under secondary use
    // (`!context.isSecondaryUseActive()`); anything else falls through to
    // the `super` rule.
    if is_candle_block(state.block())
        && !secondary_use
        && state.block().item() == Some(item)
        && prop(state, "candles").and_then(|c| c.parse::<u32>().ok()).unwrap_or(1) < 4
    {
        return true;
    }
    // `SegmentableBlock.canBeReplaced` (`LeafLitterBlock`, `FlowerBedBlock`): the same
    // item stacks onto an existing cell below 4 unless sneaking (`!secondary_use`).
    if matches!(
        name,
        "minecraft:leaf_litter" | "minecraft:pink_petals" | "minecraft:wildflowers"
    ) && !secondary_use
        && state.block().item() == Some(item)
    {
        let amount = prop(state, "segment_amount")
            .or_else(|| prop(state, "flower_amount"))
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(1);
        if amount < 4 {
            return true;
        }
    }
    // `SeaPickleBlock.canBeReplaced` (`SeaPickleBlock`): the same item
    // stacks onto a clutch below 4 pickles (the placement state cycles
    // PICKLES in the clicked cell).
    if name == "minecraft:sea_pickle"
        && state.block().item() == Some(item)
        && prop(state, "pickles").and_then(|v| v.parse::<u32>().ok()).unwrap_or(1) < 4
    {
        return true;
    }
    // `GrowingPlantBodyBlock.canBeReplaced` (`GrowingPlantBodyBlock
    // ): holding the head item never replaces the body — a kelp_plant
    // cell keeps its column when a kelp item is used on it.
    if name == "minecraft:kelp_plant"
        && Some(item) == Block::from_name("minecraft:kelp").and_then(|b| b.item())
    {
        return false;
    }
    // `BlockBehaviour.canBeReplaced` (`BlockBehaviour`) reads the
    // replaceable flag the block was registered with; the extracted
    // physics column derives it from the no-arg `canBeReplaced()`, which
    // disagrees for the dead bush and for flowing fluids (the oracle
    // replaces both cells in place).
    if name == "minecraft:dead_bush" || state.physics().liquid {
        return state.block().item() != Some(item);
    }
    if !state.physics().replaceable {
        return false;
    }
    match state.block().item() {
        Some(block_item) => block_item != item,
        None => true,
    }
}

/// `BlockPlaceContext` constructor + `getClickedPos` (BlockPlaceContext).
pub fn resolve_place_pos(
    server: &impl LevelAccess,
    clicked_pos: BlockPos,
    clicked_face: u8,
    item: Item,
    click_y_frac: f64,
    secondary_use: bool,
) -> (BlockPos, bool) {
    let clicked = at(server, clicked_pos);
    if can_be_replaced(clicked, item, true, clicked_face, click_y_frac, secondary_use) {
        (clicked_pos, true)
    } else {
        (offset(clicked_pos, clicked_face), false)
    }
}

/// `PlaceOnWaterBlockItem` — lily pad / frogspawn. `useOn` PASSes; `use`
/// clips to a water source and places on the cell above
/// (`PlaceOnWaterBlockItem`).
pub fn is_place_on_water(name: &str) -> bool {
    matches!(name, "minecraft:lily_pad" | "minecraft:frogspawn")
}

/// Item → placed block — `BlockItem.getBlock()` (`BlockItem`):
/// `blockItem.getBlock()`, which is `Item.BY_BLOCK`'s entry for the block a
/// `BlockItem` was built over (`BlockItem`'s constructor `Item.BY_BLOCK.put(block,
/// this)`). That registry is the only correct source: a hand-written name table
/// silently dropped every `BlockItem` registered with a custom item name
/// (`Items` `createBlockItemWithCustomItemName`) that it did not
/// list — glow berries → `cave_vines` (`Items`), sweet berries →
/// `sweet_berry_bush`, string → `tripwire`, redstone →
/// `redstone_wire` — so those clicks found no block and vanished.
///
/// `Block::from_name` first: eleven blocks share one item name with another
/// block (`minecraft:cauldron` is the item of `cauldron`, `water_cauldron`,
/// `lava_cauldron` and `powder_snow_cauldron`; `minecraft:big_dripleaf` of both
/// dripleaf blocks), and the block named after the item is the one its
/// `BlockItem` holds (`Items.CAULDRON = registerBlock(BlockItemIds.CAULDRON,
/// Blocks.CAULDRON)`).
pub fn block_for_item(item: Item) -> Option<Block> {
    Block::from_name(item.name()).or_else(|| Block::by_item(item))
}

/// `DoubleHighBlockItem` — double plants (`half=upper|lower`, not doors).
pub fn is_double_high(block: Block) -> bool {
    if block.is_in_tag("minecraft:doors") {
        return false;
    }
    let rec = block.record();
    rec.property_keys.iter().any(|k| *k == "half")
        && rec
            .property_values
            .iter()
            .zip(rec.property_keys.iter())
            .any(|(vals, k)| *k == "half" && vals.iter().any(|v| *v == "upper"))
}

/// `BedItem` / `*_bed` blocks.
pub fn is_bed(block: Block) -> bool {
    block.name().ends_with("_bed")
}

/// `SignItem` / hanging-sign item (opens the sign editor after place).
pub fn is_sign_item(name: &str) -> bool {
    name.ends_with("_sign") && !name.contains("wall")
}

/// `LilyPadBlock.mayPlaceOn` (`LilyPadBlock`): `fluidState.is(FluidTags.SUPPORTS_LILY_PAD)` or
/// `state.is(BlockTags.SUPPORTS_LILY_PAD)` for the cell below, and `fluidAbove.is(Fluids.EMPTY)` for the pad's own cell.
/// The fluid tag lists `minecraft:water` only (`data/minecraft/tags/fluid/supports_lily_pad.json`): the source type, so
/// flowing water does not carry a pad and any fluid in the pad's cell (lava too) blocks it.
pub fn lily_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    let below_st = at(server, below);
    let below_phys = below_st.physics();
    let fluid_supports = below_phys.has_fluid
        && mc_data::tags::contains("minecraft:fluid", "minecraft:supports_lily_pad", below_phys.fluid_type);
    let block_supports = below_st.block().is_in_tag("minecraft:supports_lily_pad");
    (fluid_supports || block_supports) && !at(server, pos).physics().has_fluid
}

/// Wall companion of a `StandingAndWallBlockItem` (`torch`→`wall_torch`,
/// `oak_sign`→`oak_wall_sign`, coral fans, banners, heads).
pub fn wall_variant(item_name: &str) -> Option<Block> {
    let wall = if item_name.ends_with("_hanging_sign") && !item_name.contains("_wall_") {
        item_name.replace("_hanging_sign", "_wall_hanging_sign")
    } else if item_name.ends_with("_sign")
        && !item_name.contains("wall")
        && !item_name.contains("hanging")
    {
        item_name.replace("_sign", "_wall_sign")
    } else if item_name.ends_with("torch") && !item_name.contains("wall") {
        // `minecraft:torch` → `minecraft:wall_torch`,
        // `minecraft:soul_torch` → `minecraft:soul_wall_torch`.
        if item_name.ends_with("_torch") {
            item_name.replace("_torch", "_wall_torch")
        } else {
            item_name.replace("torch", "wall_torch")
        }
    } else if item_name.ends_with("_banner") && !item_name.contains("wall") {
        item_name.replace("_banner", "_wall_banner")
    } else if item_name.ends_with("_skull") && !item_name.contains("wall") {
        item_name.replace("_skull", "_wall_skull")
    } else if item_name.ends_with("_head") && !item_name.contains("wall") {
        item_name.replace("_head", "_wall_head")
    } else if item_name.ends_with("_coral_fan") && !item_name.contains("wall") {
        item_name.replace("_coral_fan", "_coral_wall_fan")
    } else {
        return None;
    };
    Block::from_name(&wall)
}

/// `StandingAndWallBlockItem.attachmentDirection`: UP for hanging signs,
/// DOWN for torches/signs/banners/heads/coral fans
/// (`HangingSignItem`, `SignItem`, torch registrations).
pub fn wall_attachment_dir(item_name: &str) -> u8 {
    if item_name.ends_with("_hanging_sign") {
        dir::UP
    } else {
        dir::DOWN
    }
}

/// `BlockItem.getPlacementState` including the StandingAndWall override.
/// Does **not** apply `isUnobstructed` (entity AABBs live on the server).
pub fn get_placement_state(server: &mut impl LevelAccess, ctx: &PlaceContext) -> Option<BlockState> {
    let name = ctx.item.name();
    let st = if wall_variant(name).is_some() {
        standing_and_wall_state(server, ctx)?
    } else {
        state_for_placement(server, ctx)?
    };
    if is_bed(ctx.block) {
        let facing = prop(st, "facing").and_then(dir::from_name)?;
        let head = offset(ctx.pos, facing);
        let head_st = at(server, head);
        if !can_be_replaced(head_st, ctx.item, false, facing, 0.5, false) {
            return None;
        }
    }
    if is_double_high(ctx.block) {
        let above = BlockPos::new(ctx.pos.x, ctx.pos.y + 1, ctx.pos.z);
        if !can_be_replaced(at(server, above), ctx.item, false, dir::UP, 0.0, false) {
            return None;
        }
    }
    if wall_variant(name).is_none() && !can_survive_state(server, st, ctx.pos) {
        return None;
    }
    Some(st)
}

/// One click on a block item, as `BlockItem.useOn` receives it: the hit (`UseOnContext.getHitResult`) and the placer's
/// look and sneak (`UseOnContext.getPlayer`).
#[derive(Clone, Copy, Debug)]
pub struct ItemClick {
    /// `BlockHitResult.getBlockPos`.
    pub clicked_pos: BlockPos,
    /// `BlockHitResult.getDirection` (the clicked face).
    pub face: u8,
    /// `BlockHitResult.getLocation` relative to `clicked_pos` (`BlockPlaceContext.getClickLocation`).
    pub cursor: (f64, f64, f64),
    /// `BlockHitResult.isInside`.
    pub inside: bool,
    /// The placer's yaw, pitch and sneak (`Player.getYRot`, `getXRot`, `isSecondaryUseActive`).
    pub yaw: f32,
    pub x_rot: f32,
    pub sneak: bool,
    /// The item in hand, and the block it writes (`BlockItem.getBlock`).
    pub item: Item,
    pub standing: Block,
    /// `Player.canUseGameMasterBlocks` (`Player`): creative
    /// (`abilities.instabuild`) and the gamemaster permission. The
    /// game-master blocks refuse every other placer.
    pub can_use_game_master_blocks: bool,
}

/// The blocks a non-gamemaster placer cannot place (`Player.canUseGameMasterBlocks`
/// read on the `BlockItem` placement path): the command blocks, the
/// structure and jigsaw blocks and the test blocks.
pub fn is_game_master_block(block: Block) -> bool {
    matches!(
        block.name(),
        "minecraft:command_block"
            | "minecraft:chain_command_block"
            | "minecraft:repeating_command_block"
            | "minecraft:structure_block"
            | "minecraft:jigsaw"
            | "minecraft:test_block"
            | "minecraft:test_instance_block"
    )
}

/// The placement `BlockItem.place` writes, once its state is known.
#[derive(Clone, Copy, Debug)]
pub struct ItemPlan {
    /// `BlockPlaceContext.getClickedPos` after the replace rule and the scaffolding walk.
    pub pos: BlockPos,
    /// The state `getPlacementState` returned.
    pub state: BlockState,
    /// The context it was computed in.
    pub ctx: PlaceContext,
}

/// `BlockItem.place` up to `placeBlock` (`BlockItem`), shared by the server and the parity probe: the replace
/// rule that picks the cell (`BlockPlaceContext, 51-56`), `canPlace` (`BlockPlaceContext`), the
/// scaffolding walk (`ScaffoldingBlockItem.updatePlacementContext`) and `getPlacementState`. `None` is a refused use.
/// `isUnobstructed` stays with the caller, because it needs the entities (`placement_fits`).
pub fn plan_item_placement(server: &mut impl LevelAccess, click: &ItemClick) -> Option<ItemPlan> {
    if is_game_master_block(click.standing) && !click.can_use_game_master_blocks {
        return None;
    }
    let (mut pos, mut replacing) =
        resolve_place_pos(&*server, click.clicked_pos, click.face, click.item, click.cursor.1, click.sneak);
    if !replacing && !can_be_replaced(at(&*server, pos), click.item, false, click.face, click.cursor.1, click.sneak) {
        return None;
    }
    let mut ctx = PlaceContext {
        pos,
        clicked_pos: click.clicked_pos,
        replacing_clicked: replacing,
        clicked_face: click.face,
        cursor: click.cursor,
        yaw: click.yaw,
        x_rot: click.x_rot,
        item: click.item,
        block: click.standing,
        secondary_use: click.sneak,
    };
    if click.standing.name() == "minecraft:scaffolding" {
        let (np, nr) = scaffolding_update_pos(&*server, &ctx, click.sneak, click.inside)?;
        pos = np;
        replacing = nr;
        ctx.pos = pos;
        ctx.replacing_clicked = replacing;
    }
    let state = get_placement_state(server, &ctx)?;
    Some(ItemPlan { pos, state, ctx })
}

/// `Level.isUnobstructed(state, pos, placementContext)` (`CollisionGetter`, `EntityGetter`) over the
/// boxes of the entities that can obstruct a placement. An empty collision shape always fits.
pub fn placement_fits(state: BlockState, pos: BlockPos, entity_boxes: &[mc_data::math::Aabb]) -> bool {
    // A placed offset block (bamboo / pointed dripstone) obstructs at its
    // per-column shifted shape, as vanilla `isUnobstructed` reads it.
    let boxes = state.collision_shape_at(pos.x, pos.z);
    if boxes.is_empty() {
        return true;
    }
    let world: Vec<mc_data::math::Aabb> =
        boxes.iter().map(|b| b.moved(pos.x as f64, pos.y as f64, pos.z as f64)).collect();
    !entity_boxes.iter().any(|e| world.iter().any(|w| w.intersects(e)))
}

/// The `Level.setBlock` flags `BlockItem.placeBlock` writes a placed block with (`BlockItem`): 11 for
/// every block item. `DoubleHighBlockItem` (`DoubleHighBlockItem`) writes the upper half with 27 first, see
/// `double_high_pre_place`; `BedItem` does not override `placeBlock`, so a bed's foot takes the same 11.
pub fn placed_block_flags() -> u32 {
    flags::UPDATE_ALL_IMMEDIATE
}

/// `WallSkullBlock.getStateForPlacement` (`WallSkullBlock`): the first horizontal nearest looking direction whose
/// neighbour this item cannot replace makes the head face away from it; when every horizontal neighbour is replaceable the
/// placement is refused. A head never pops: `WallSkullBlock` and `AbstractSkullBlock` have no `canSurvive` or `updateShape`.
pub fn wall_skull_place(server: &impl LevelAccess, me: BlockState, ctx: &PlaceContext) -> Option<BlockState> {
    for d in dir::nearest_looking_dirs(ctx.yaw, ctx.x_rot, ctx.replacing_clicked, ctx.clicked_face) {
        if !dir::is_horizontal(d) {
            continue;
        }
        let state = set(me, "facing", dir::name(dir::opposite(d)));
        let neighbour = at(server, offset(ctx.pos, d));
        if !can_be_replaced(neighbour, ctx.item, ctx.replacing_clicked, ctx.clicked_face, ctx.cursor.1, ctx.secondary_use) {
            return Some(state);
        }
    }
    None
}

/// `AbstractSkullBlock.getStateForPlacement` (`AbstractSkullBlock`): POWERED is the signal at the clicked block.
/// Only the heads and skulls with a `powered` property take it.
pub fn skull_powered(server: &impl LevelAccess, state: BlockState, clicked: BlockPos) -> BlockState {
    if state.property("powered").is_none() {
        return state;
    }
    let powered = super::redstone::has_neighbor_signal(server, clicked);
    super::set(state, "powered", if powered { "true" } else { "false" })
}

/// `WallHangingSignBlock.getStateForPlacement` (`WallHangingSignBlock`): the first horizontal nearest looking
/// direction off the clicked face's axis whose facing passes `canPlace` wins. A hanging wall sign hangs from a
/// support on either side of it, which is a sturdy face or another wall hanging sign on the same axis (`canAttachTo`,
/// ). `canSurvive` is the default (always true), so the sign never pops from its support.
pub fn wall_hanging_sign_place(server: &impl LevelAccess, me: BlockState, ctx: &PlaceContext) -> Option<BlockState> {
    for d in dir::nearest_looking_dirs(ctx.yaw, ctx.x_rot, ctx.replacing_clicked, ctx.clicked_face) {
        if !dir::is_horizontal(d) || dir::axis(d) == dir::axis(ctx.clicked_face) {
            continue;
        }
        let facing = dir::opposite(d);
        let clockwise = dir::clockwise(facing);
        let counter = dir::counter_clockwise(facing);
        let supported = can_attach_hanging(server, facing, offset(ctx.pos, clockwise), counter)
            || can_attach_hanging(server, facing, offset(ctx.pos, counter), clockwise);
        if supported {
            return Some(set(me, "facing", dir::name(facing)));
        }
    }
    None
}

/// `WallHangingSignBlock.canAttachTo` for a hanging wall sign facing `facing`.
fn can_attach_hanging(server: &impl LevelAccess, facing: u8, attach_pos: BlockPos, attach_face: u8) -> bool {
    let attach = at(server, attach_pos);
    if attach.block().is_in_tag("minecraft:wall_hanging_signs") {
        return prop(attach, "facing")
            .and_then(dir::from_name)
            .is_some_and(|f| dir::axis(f) == dir::axis(facing));
    }
    super::sturdy(server, attach_pos, attach_face)
}

/// `StandingAndWallBlockItem.getPlacementState` (StandingAndWallBlockItem).
fn standing_and_wall_state(server: &mut impl LevelAccess, ctx: &PlaceContext) -> Option<BlockState> {
    let standing = Block::from_name(ctx.item.name())?;
    let wall = wall_variant(ctx.item.name())?;
    let attachment = wall_attachment_dir(ctx.item.name());
    let skip = dir::opposite(attachment);
    let mut wall_ctx = *ctx;
    wall_ctx.block = wall;
    let wall_state = state_for_placement(server, &wall_ctx);
    let dirs = dir::nearest_looking_dirs(ctx.yaw, ctx.x_rot, ctx.replacing_clicked, ctx.clicked_face);
    for d in dirs {
        if d == skip {
            continue;
        }
        let cand = if d == attachment {
            let mut c = *ctx;
            c.block = standing;
            state_for_placement(server, &c)
        } else {
            wall_state
        };
        if let Some(st) = cand {
            if can_survive_state(server, st, ctx.pos) {
                return Some(st);
            }
        }
    }
    None
}

/// `BlockItem.updateBlockEntityComponents` (`BlockItem`): once the stack's components seed the new block
/// entity, `entity.setChanged()` runs. `ShelfBlockEntity.setChanged()` (`ShelfBlockEntity`) posts
/// `BLOCK_ACTIVATE` at the cell with the entity's block state as context, before the `BLOCK_PLACE` event.
/// Every other block entity's `setChanged` posts nothing.
pub fn block_entity_changed_on_place(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if crate::shelf::is_shelf(state.block().name()) {
        server.game_event_at(crate::game_event::GameEvent::BLOCK_ACTIVATE, pos, crate::game_event::GameEventCtx::of_state(Some(state)));
    }
}

/// `Block.setPlacedBy`: door upper half, bed head, double-plant upper
/// (`DoorBlock`, `BedBlock`,
/// `DoublePlantBlock`).
#[inline(always)]
pub fn set_placed_by(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    set_placed_by_dyn(server, pos, state);
}

/// Non-generic core of [`set_placed_by`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn set_placed_by_dyn(mut server: &mut dyn LevelAccess, pos: BlockPos, state: BlockState) {
    let server = &mut server;
    let block = state.block();
    // `DiodeBlock.setPlacedBy` (`DiodeBlock`).
    if super::diode::is_diode(state) {
        super::diode::set_placed_by(server, pos, state);
    }
    // `CrafterBlock.setPlacedBy` (`CrafterBlock`): a crafter placed already
    // triggered starts its 4-tick craft.
    if block.name() == "minecraft:crafter" && prop(state, "triggered") == Some("true") {
        server.schedule_block_tick(pos, block, 4, 0);
    }
    // `TripWireHookBlock.setPlacedBy` (`TripWireHookBlock`): recalculate the hook
    // against the strings already in place.
    if super::tripwire::is_hook(state) {
        super::tripwire::hook_placed_by(server, pos, state);
    }
    // `CoralBlock.getStateForPlacement` schedules the die tick in the
    // placement resolver (`state_for_placement_dyn`), before the write's
    // neighbour updates — not here (see `mod.rs`).
    // `DriedGhastBlock.setPlacedBy` (`DriedGhastBlock`).
    if block.name() == "minecraft:dried_ghast" {
        super::dried_ghast::placed_by(server, pos, state);
    }
    if block.is_in_tag("minecraft:doors") {
        let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
        let mut upper = set(state, "half", "upper");
        if upper.property("waterlogged").is_some() {
            upper = set(
                upper,
                "waterlogged",
                if super::is_water_fluid(server, above) {
                    "true"
                } else {
                    "false"
                },
            );
        }
        server.set_block(above, upper, flags::UPDATE_CLIENTS | flags::UPDATE_NEIGHBORS);
        return;
    }
    if is_bed(block) {
        let facing = prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH);
        let head = offset(pos, facing);
        let head_st = set(state, "part", "head");
        server.set_block(head, head_st, flags::UPDATE_CLIENTS | flags::UPDATE_NEIGHBORS);
        return;
    }
    if is_double_high(block) {
        let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
        let mut upper = set(block.default_state(), "half", "upper");
        if upper.property("waterlogged").is_some() {
            upper = set(
                upper,
                "waterlogged",
                if super::is_water_fluid(server, above) {
                    "true"
                } else {
                    "false"
                },
            );
        }
        server.set_block(above, upper, flags::UPDATE_CLIENTS | flags::UPDATE_NEIGHBORS);
    }
}

/// `DoubleHighBlockItem.placeBlock` (`DoubleHighBlockItem`): write
/// water-or-air into the upper cell with flags 27 before the lower half so
/// the upper isn't replace-blocked. Returns the flags for the lower write.
pub fn double_high_pre_place(server: &mut impl LevelAccess, pos: BlockPos) {
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    let filler = if super::is_water_fluid(server, above) {
        Block::from_name("minecraft:water")
            .map(|b| b.default_state())
            .unwrap_or(BlockState::AIR)
    } else {
        BlockState::AIR
    };
    // 27 = NEIGHBORS|CLIENTS|IMMEDIATE|KNOWN_SHAPE (`DoubleHighBlockItem`).
    server.set_block(
        above,
        filler,
        flags::UPDATE_NEIGHBORS
            | flags::UPDATE_CLIENTS
            | flags::UPDATE_IMMEDIATE
            | flags::UPDATE_KNOWN_SHAPE,
    );
}

/// `ScaffoldingBlockItem.updatePlacementContext` (`ScaffoldingBlockItem`).
/// Returns `None` when placement is refused; otherwise the (possibly walked)
/// clicked pos / replacing flag.
pub fn scaffolding_update_pos(
    server: &impl LevelAccess,
    ctx: &PlaceContext,
    sneaking: bool,
    inside: bool,
) -> Option<(BlockPos, bool)> {
    let block = ctx.block;
    let replaced = at(server, ctx.pos);
    if replaced.block() != block {
        // Distance-7 tips refuse a fresh scaffold (`ScaffoldingBlock.getDistance == 7`).
        let d = super::misc::scaffold_distance_for(server, ctx.pos);
        return if d == 7 { None } else { Some((ctx.pos, ctx.replacing_clicked)) };
    }
    let direction = if sneaking {
        if inside {
            dir::opposite(ctx.clicked_face)
        } else {
            ctx.clicked_face
        }
    } else if ctx.clicked_face == dir::UP {
        dir::from_yaw(ctx.yaw as f64)
    } else {
        dir::UP
    };
    let mut cursor = offset(ctx.pos, direction);
    let mut horiz = 0u32;
    while horiz < 7 {
        let st = at(server, cursor);
        if st.block() != block {
            if can_be_replaced(st, ctx.item, false, direction, 0.5, false) {
                return Some((cursor, true));
            }
            break;
        }
        cursor = offset(cursor, direction);
        if dir::axis(direction) != "y" {
            horiz += 1;
        }
    }
    None
}

/// Copy every shared property from `from` onto `to_block.default_state`
/// (`Block.withPropertiesOf`).
pub fn with_properties_of(from: BlockState, to_block: Block) -> BlockState {
    let mut s = to_block.default_state();
    for key in from.block().record().property_keys {
        if let Some(v) = from.property(key) {
            s = s.with_property(key, v).unwrap_or(s);
        }
    }
    s
}

/// The 16 `RotationSegment` values as property strings.
const SEGMENT_NAMES: [&str; 16] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15"];

/// `SegmentedAnglePrecision.fromDegrees` for 16-step rotation
/// (`Math.round(deg * 16/360) & 15`).
pub fn rotation_segment(degrees: f32) -> &'static str {
    // Java `Math.round(float)` = `floor(x + 0.5)` (`SegmentedAnglePrecision.fromDegrees`).
    let r = (degrees * (16.0 / 360.0) + 0.5).floor() as i32;
    SEGMENT_NAMES[(r & 15) as usize]
}

/// `RotationSegment.convertToSegment(Direction)` (`RotationSegment`): `get2DDataValue() << 2`.
fn direction_segment(d: u8) -> &'static str {
    let data_2d = match d {
        dir::SOUTH => 0,
        dir::WEST => 1,
        dir::NORTH => 2,
        _ => 3,
    };
    SEGMENT_NAMES[(data_2d << 2) as usize]
}

/// `RotationSegment.convertToDirection` (`RotationSegment`) for the four cardinal segments.
fn segment_direction(segment: &str) -> Option<u8> {
    match segment {
        "0" => Some(dir::NORTH),
        "4" => Some(dir::EAST),
        "8" => Some(dir::SOUTH),
        "12" => Some(dir::WEST),
        _ => None,
    }
}

/// `CeilingHangingSignBlock.getStateForPlacement` (`CeilingHangingSignBlock`). The sign is attached to the middle of
/// its support (`attached=true`, rotated with the placer) unless the block above has a full bottom face and the placer is not
/// sneaking. A hanging sign above on the same axis as the placer's look hangs this one from its side instead (`Axis.test`).
pub fn ceiling_hanging_sign_place(server: &impl LevelAccess, me: BlockState, ctx: &PlaceContext) -> BlockState {
    let above = BlockPos::new(ctx.pos.x, ctx.pos.y + 1, ctx.pos.z);
    let state_above = at(server, above);
    let look = dir::from_yaw(ctx.yaw as f64);
    let mut attached = !super::collision_face_full(server, above, dir::DOWN) || ctx.secondary_use;
    if state_above.block().is_in_tag("minecraft:all_hanging_signs") && !ctx.secondary_use {
        let above_dir = match prop(state_above, "facing") {
            Some(facing) => dir::from_name(facing),
            None => prop(state_above, "rotation").and_then(segment_direction),
        };
        if above_dir.is_some_and(|d| dir::axis(d) == dir::axis(look)) {
            attached = false;
        }
    }
    let rotation = if attached { rotation_segment(ctx.yaw + 180.0) } else { direction_segment(dir::opposite(look)) };
    let attached = if attached { "true" } else { "false" };
    set(set(me, "attached", attached), "rotation", rotation)
}
