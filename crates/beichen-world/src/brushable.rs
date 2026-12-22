//! Brushable block entity — port of
//! `BrushableBlockEntity` (26.2) and
//! the block's own tick hooks from `BrushableBlock`
//! (26.2): the suspicious sand and gravel a brush uncovers.
//!
//! Runtime state lives in [`World::brushables`], the per-level BE list (the
//! chiseled-bookshelf / jukebox convention), and persists through the chunk's
//! stored BE compound (`BrushableBlockEntity`). The brush click
//! (`BrushItem.onUseTick`) and the item drop live in `beichen-server`'s
//! `gameplay::brushable`; this module owns the counters, the `DUSTED` stage
//! math, the loot unpack and the reset tick.
//!
//! Loot: vanilla rolls `lootTable.getRandomItems(params, lootTableSeed)`
//! (`BrushableBlockEntity`), which seeds `RandomSource.create(seed)` for a
//! non-zero seed (`LootContext`). The port resolves the table by name
//! through the caller and rolls it there: the table content, weights and functions
//! are vanilla, and so is the per-seed draw sequence (the loot evaluator is generic
//! over `LootRng`, which the server implements for `mc_random::RandomSource`).
//!
//! Port-wide omissions: the `getUpdateTag` client packet is the
//! host's; the advancement trigger `GENERATE_LOOT` has no advancement
//! port.

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_nbt::{Compound, Tag};
use mc_protocol::item::ItemStack;

use crate::blocks;
use crate::items_nbt::{empty_stack, stack_from_nbt, stack_to_nbt};
use crate::state::World;

/// `BrushableBlockEntity.BRUSH_COOLDOWN_TICKS`.
pub const BRUSH_COOLDOWN_TICKS: i64 = 10;
/// `BrushableBlockEntity.BRUSH_RESET_TICKS`.
pub const BRUSH_RESET_TICKS: i64 = 40;
/// `BrushableBlockEntity.REQUIRED_BRUSHES_TO_BREAK`.
pub const REQUIRED_BRUSHES_TO_BREAK: i32 = 10;
/// `BrushableBlock.TICK_DELAY` (`BrushableBlock`), the delay of every
/// `scheduleTick` the block and its entity ask for.
pub const TICK_DELAY: i32 = 2;

/// `BrushableBlockEntity` runtime state.
#[derive(Clone, Debug, Default)]
pub struct Brushable {
    brush_count: i32,
    brush_count_resets_at: i64,
    cool_down_ends_at: i64,
    /// `item`; `None` is `ItemStack.EMPTY`.
    item: Option<ItemStack>,
    hit_direction: Option<u8>,
    /// `lootTable`: the table name still to unpack, `None` once unpacked.
    loot_table: Option<String>,
    loot_table_seed: i64,
}

/// What a brush hit does to the block, as data for the host. The host runs the
/// `scheduleTick`, the `DUSTED` write and the completion
///  from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrushOutcome {
    /// Cooldown still running: nothing else happens.
    Cooling,
    /// Brushed, not yet finished: the block gets a delay-2 tick and,
    /// when the stage changed, the new `DUSTED` value.
    Brushed { dusted: Option<i32> },
    /// The tenth brush: `brushingCompleted` runs. The brush takes
    /// one point of durability (`BrushItem`).
    Completed,
}

impl Brushable {
    /// `new BrushableBlockEntity`: every counter at zero.
    pub fn empty() -> Self {
        Self::default()
    }

    /// `setLootTable(lootTable, seed)`.
    pub fn set_loot_table(&mut self, table: &str, seed: i64) {
        self.loot_table = Some(table.to_string());
        self.loot_table_seed = seed;
    }

    /// The table still to unpack (`lootTable`), if any.
    pub fn loot_table(&self) -> Option<&str> {
        self.loot_table.as_deref()
    }

    pub fn loot_table_seed(&self) -> i64 {
        self.loot_table_seed
    }

    /// `getHitDirection`, a `Direction` 3D data value.
    pub fn hit_direction(&self) -> Option<u8> {
        self.hit_direction
    }

    /// `getItem`; the empty stack when nothing is buried.
    pub fn item(&self) -> ItemStack {
        self.item.clone().unwrap_or_else(empty_stack)
    }

    /// `getCompletionState`: the `DUSTED` stage for the count.
    pub fn completion_state(&self) -> i32 {
        if self.brush_count == 0 {
            0
        } else if self.brush_count < 3 {
            1
        } else if self.brush_count < 6 {
            2
        } else {
            3
        }
    }

    pub fn brush_count(&self) -> i32 {
        self.brush_count
    }

    /// `brush(gameTime, level, user, direction, brush)` minus the
    /// world writes. The hit direction latches on the first brush,
    /// the reset window moves to `gameTime + 40` on every call, the
    /// cooldown gates the hit, then the loot unpack and the
    /// count. `unpack` rolls a pending table once and returns the
    /// buried stack.
    pub fn brush(
        &mut self,
        game_time: i64,
        direction: u8,
        unpack: &mut dyn FnMut(&str, i64) -> ItemStack,
    ) -> BrushOutcome {
        if self.hit_direction.is_none() {
            self.hit_direction = Some(direction);
        }
        self.brush_count_resets_at = game_time + BRUSH_RESET_TICKS;
        if game_time < self.cool_down_ends_at {
            return BrushOutcome::Cooling;
        }
        self.cool_down_ends_at = game_time + BRUSH_COOLDOWN_TICKS;
        self.unpack_loot_table(unpack);
        let previous = self.completion_state();
        self.brush_count += 1;
        if self.brush_count >= REQUIRED_BRUSHES_TO_BREAK {
            return BrushOutcome::Completed;
        }
        let completion = self.completion_state();
        BrushOutcome::Brushed {
            dusted: (previous != completion).then_some(completion),
        }
    }

    /// `unpackLootTable`: roll the pending table once and bury the
    /// result. Vanilla keeps the first stack of a multi-stack roll and logs the
    /// rest away; the port keeps the first stack too.
    fn unpack_loot_table(&mut self, unpack: &mut dyn FnMut(&str, i64) -> ItemStack) {
        let Some(table) = self.loot_table.clone() else {
            return;
        };
        self.item = Some(unpack(&table, self.loot_table_seed));
        self.loot_table = None;
    }

    /// `dropContent`: unpack the pending loot, then, when something
    /// is buried, split off `draw()` (`nextInt(21) + 10`) and drop it.
    /// The rest is discarded: `this.item = ItemStack.EMPTY` runs after
    /// the single spawn. Returns the stack the caller spawns, if any.
    pub fn take_drop(
        &mut self,
        unpack: &mut dyn FnMut(&str, i64) -> ItemStack,
        draw: &mut dyn FnMut() -> i32,
    ) -> Option<ItemStack> {
        self.unpack_loot_table(unpack);
        let buried = self.item.take()?;
        if buried.is_empty() {
            return None;
        }
        // `ItemStack.split(amount)` (`ItemStack`) on the buried stack.
        let mut out = buried;
        out.count = draw().min(out.count);
        Some(out)
    }

    /// `checkReset`: the decay of a half-brushed block. Returns the
    /// new `DUSTED` stage when it changed, and whether the tick
    /// is rescheduled.
    pub fn check_reset(&mut self, game_time: i64) -> (Option<i32>, bool) {
        let mut dusted = None;
        if self.brush_count != 0 && game_time >= self.brush_count_resets_at {
            let previous = self.completion_state();
            self.brush_count = (self.brush_count - 2).max(0);
            let completion = self.completion_state();
            if previous != completion {
                dusted = Some(completion);
            }
            self.brush_count_resets_at = game_time + 4;
        }
        if self.brush_count == 0 {
            self.hit_direction = None;
            self.brush_count_resets_at = 0;
            self.cool_down_ends_at = 0;
            (dusted, false)
        } else {
            (dusted, true)
        }
    }

    /// `loadAdditional`: a stored loot table wins over the item
    /// (`tryLoadLootTable`); the hit direction is read back even
    /// though `saveAdditional` never writes it.
    pub fn from_nbt(tag: &Compound) -> Self {
        let mut be = Self::empty();
        be.load_from_nbt(tag);
        be
    }

    /// `loadAdditional` on the existing object: only the fields it reads change;
    /// brush progress and cooldown counters are transient.
    pub fn load_from_nbt(&mut self, tag: &Compound) {
        self.loot_table = tag.get_str("LootTable").map(str::to_string);
        self.loot_table_seed = match tag.get("LootTableSeed") {
            Some(Tag::Long(v)) => *v,
            _ => 0,
        };
        self.item = if self.loot_table.is_none() {
            tag.get_compound("item").and_then(stack_from_nbt)
        } else {
            None
        };
        self.hit_direction = match tag.get("hit_direction") {
            Some(Tag::Byte(v)) => Some(*v as u8),
            _ => None,
        };
    }

    /// `saveAdditional` with `trySaveLootTable`: a
    /// pending table is written instead of the item. The hit direction and the
    /// counters are not saved (`getUpdateTag` / the transient fields).
    pub fn to_nbt(&self) -> Compound {
        let mut tag = Compound::new();
        if let Some(table) = &self.loot_table {
            tag.insert("LootTable", Tag::String(table.clone()));
            if self.loot_table_seed != 0 {
                tag.insert("LootTableSeed", Tag::Long(self.loot_table_seed));
            }
        } else if let Some(item) = self.item.as_ref().filter(|s| !s.is_empty()) {
            tag.insert("item", Tag::Compound(stack_to_nbt(item)));
        }
        tag
    }
}

/// `BrushableBlock` (`BrushableBlock`) and its `BrushableBlockEntity`:
/// the two suspicious blocks.
pub fn is_brushable(name: &str) -> bool {
    matches!(name, "minecraft:suspicious_sand" | "minecraft:suspicious_gravel")
}

/// `state.getValue(BlockStateProperties.DUSTED)`.
pub fn dusted_of(state: BlockState) -> i32 {
    blocks::prop(state, "dusted").and_then(|v| v.parse().ok()).unwrap_or(0)
}

/// `state.setValue(BlockStateProperties.DUSTED, stage)`.
pub fn with_dusted(state: BlockState, stage: i32) -> BlockState {
    blocks::set(state, "dusted", &stage.to_string())
}

impl World {
    /// Register the brushable BE at `pos` if missing, loading from NBT
    /// (`BrushableBlock.newBlockEntity`, `BrushableBlock`).
    pub fn ensure_brushable(&mut self, pos: BlockPos) {
        if self.brushables.iter().any(|(p, _)| *p == pos) {
            return;
        }
        let be = self.block_entity(pos).map(Brushable::from_nbt).unwrap_or_else(Brushable::empty);
        self.brushables.push((pos, be));
    }

    pub fn remove_brushable(&mut self, pos: BlockPos) {
        self.brushables.retain(|(p, _)| *p != pos);
    }

    pub fn brushable(&self, pos: BlockPos) -> Option<&Brushable> {
        self.brushables.iter().find(|(p, _)| *p == pos).map(|(_, b)| b)
    }

    pub fn brushable_mut(&mut self, pos: BlockPos) -> Option<&mut Brushable> {
        self.brushables.iter_mut().find(|(p, _)| *p == pos).map(|(_, b)| b)
    }

    /// Save only the live archaeology fields over the original compound. An
    /// autosave queued before replacement must not touch the new block.
    pub fn persist_brushable(&mut self, pos: BlockPos) {
        let state = self.block_state(pos);
        if !is_brushable(state.block().name()) {
            return;
        }
        if let Some(std::borrow::Cow::Owned(tag)) = self.live_block_entity_for_state(pos, state) {
            self.set_block_entity(pos, tag);
        }
    }

    /// Scan a freshly loaded chunk for brushable BEs.
    pub fn register_brushables_in_chunk(&mut self, chunk: mc_data::math::ChunkPos) {
        let tags: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| t.get_str("id").is_some_and(|id| matches!(id, "minecraft:brushable_block" | "brushable_block")))
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (p, tag) in tags {
            if self.brushables.iter().any(|(q, _)| *q == p) {
                continue;
            }
            self.brushables.push((p, Brushable::from_nbt(&tag)));
        }
    }

    /// Persist and drop the brushable BEs of a chunk that is about to unload.
    pub fn unload_brushables_in_chunk(&mut self, chunk: mc_data::math::ChunkPos) {
        let going: Vec<BlockPos> = self
            .brushables
            .iter()
            .filter(|(p, _)| mc_data::math::ChunkPos::new(p.x >> 4, p.z >> 4) == chunk)
            .map(|(p, _)| *p)
            .collect();
        for p in going {
            self.persist_brushable(p);
        }
        self.brushables.retain(|(p, _)| mc_data::math::ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
    }
}
