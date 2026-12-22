//! `CommandBlockEntity` + `BaseCommandBlock` — the command block's state and
//! its execution rules.
//!
//! Vanilla anchors: `CommandBlockEntity`
//! (the mode/auto/powered/conditionMet state and the persistence shape) and
//! `BaseCommandBlock` (the command text, the
//! `lastExecution` dedupe, `trackOutput`/`lastOutput`, `successCount`).
//!
//! Runtime state lives in [`World::command_blocks`], the per-level BE list
//! (the beehive/jukebox convention), and persists through the chunk's stored
//! BE compound. The dispatch side — actually running the command on the
//! server, the block's scheduled tick, the chain walk and the
//! `/gamerule command_blocks_work` gate — lives in `beichen-server`'s
//! `gameplay::command_block`, because it needs the command dispatcher.

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_nbt::{Compound, Tag};

use crate::state::World;

/// `CommandBlockEntity.Mode` (`CommandBlockEntity`): derived
/// from the block, not stored (`getMode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// `chain_command_block` — runs only down a chain.
    Sequence,
    /// `repeating_command_block` — re-schedules itself every tick.
    Auto,
    /// `command_block` — runs on a rising redstone edge.
    Redstone,
}

/// `CommandBlockEntity` state (`CommandBlockEntity`)
/// plus the `BaseCommandBlock` fields (`BaseCommandBlock`).
#[derive(Clone, Debug)]
pub struct CommandBlock {
    /// `BaseCommandBlock.command`, empty until the set-command packet.
    pub command: String,
    /// `BaseCommandBlock.successCount`: the last execution's successes,
    /// also the comparator output (`CommandBlock.getAnalogOutputSignal`).
    pub success_count: i32,
    /// `BaseCommandBlock.trackOutput` (default true).
    pub track_output: bool,
    /// `BaseCommandBlock.lastOutput` as serialized SNBT text; `None`
    /// is `CommonComponents.EMPTY` (`getLastOutput`).
    pub last_output: Option<String>,
    /// `BaseCommandBlock.lastExecution` (`-1` = never).
    pub last_execution: i64,
    /// `BaseCommandBlock.updateLastExecution` (default true).
    pub update_last_execution: bool,
    /// `CommandBlockEntity.powered`.
    pub powered: bool,
    /// `CommandBlockEntity.auto`: the block's `automatic` template flag.
    pub auto: bool,
    /// `CommandBlockEntity.conditionMet`.
    pub condition_met: bool,
}

impl Default for CommandBlock {
    fn default() -> Self {
        Self {
            command: String::new(),
            success_count: 0,
            // `trackOutput` default true, `lastExecution` default -1
            // (`BaseCommandBlock`).
            track_output: true,
            last_output: None,
            last_execution: -1,
            update_last_execution: true,
            // `DEFAULT_POWERED`/`DEFAULT_CONDITION_MET`/`DEFAULT_AUTOMATIC` are
            // all false (`CommandBlockEntity`).
            powered: false,
            auto: false,
            condition_met: false,
        }
    }
}

/// `CommandBlockEntity.getMode`'s block test (`CommandBlockEntity`).
pub fn is_command_block_name(name: &str) -> bool {
    matches!(
        name,
        "minecraft:command_block" | "minecraft:chain_command_block" | "minecraft:repeating_command_block"
    )
}

impl CommandBlock {
    /// `CommandBlockEntity.getMode`: the block decides the mode.
    pub fn mode(block_name: &str) -> Mode {
        match block_name {
            "minecraft:repeating_command_block" => Mode::Auto,
            "minecraft:chain_command_block" => Mode::Sequence,
            _ => Mode::Redstone,
        }
    }

    /// `BaseCommandBlock.save` — the per-BE fields that are not the
    /// block's own state.
    pub fn to_nbt(&self) -> Compound {
        let mut t = Compound::new();
        t.insert("Command", Tag::String(self.command.clone()));
        t.insert("SuccessCount", Tag::Int(self.success_count));
        t.insert("TrackOutput", Tag::Byte(i8::from(self.track_output)));
        if self.track_output {
            if let Some(out) = &self.last_output {
                t.insert("LastOutput", Tag::String(out.clone()));
            }
        }
        t.insert("UpdateLastExecution", Tag::Byte(i8::from(self.update_last_execution)));
        // `if (this.updateLastExecution && this.lastExecution != -1L)`
        // (`BaseCommandBlock`).
        if self.update_last_execution && self.last_execution != -1 {
            t.insert("LastExecution", Tag::Long(self.last_execution));
        }
        t.insert("powered", Tag::Byte(i8::from(self.powered)));
        t.insert("conditionMet", Tag::Byte(i8::from(self.condition_met)));
        t.insert("auto", Tag::Byte(i8::from(self.auto)));
        t
    }

    /// `BaseCommandBlock.load` + `CommandBlockEntity.loadAdditional`
    /// .
    pub fn from_nbt(t: &Compound) -> Self {
        let track_output = t.get_byte("TrackOutput").map(|b| b != 0).unwrap_or(true);
        let update_last_execution = t.get_byte("UpdateLastExecution").map(|b| b != 0).unwrap_or(true);
        Self {
            command: t.get_str("Command").unwrap_or("").to_string(),
            success_count: t.get_int("SuccessCount").unwrap_or(0),
            track_output,
            // `else { this.lastOutput = null; }` (`BaseCommandBlock`).
            last_output: if track_output {
                t.get_str("LastOutput").map(str::to_string)
            } else {
                None
            },
            update_last_execution,
            // `else { this.lastExecution = -1L; }`.
            last_execution: if update_last_execution {
                t.get_long("LastExecution").unwrap_or(-1)
            } else {
                -1
            },
            powered: t.get_byte("powered").map(|b| b != 0).unwrap_or(false),
            condition_met: t.get_byte("conditionMet").map(|b| b != 0).unwrap_or(false),
            auto: t.get_byte("auto").map(|b| b != 0).unwrap_or(false),
        }
    }

    /// `BaseCommandBlock.setCommand`: the new text resets the count.
    pub fn set_command(&mut self, command: String) {
        self.command = command;
        self.success_count = 0;
    }
}

impl World {
    /// Register the command-block BE at `pos` if missing, loading from NBT.
    pub fn ensure_command_block(&mut self, pos: BlockPos) {
        if self.command_blocks.iter().any(|(p, _)| *p == pos) {
            return;
        }
        // `CommandBlock.newBlockEntity` sets `automatic` from the block's own
        // `automatic` template flag (`CommandBlock`) — only the
        // repeating block ships `automatic = true`.
        let default_auto = self.block_state(pos).block().name() == "minecraft:repeating_command_block";
        let mut cb = self
            .block_entity(pos)
            .map(Self::command_block_from_stored)
            .unwrap_or_default();
        if self.block_entity(pos).is_none() {
            cb.auto = default_auto;
        }
        self.command_blocks.push((pos, cb));
    }

    fn command_block_from_stored(t: &Compound) -> CommandBlock {
        CommandBlock::from_nbt(t)
    }

    pub fn remove_command_block(&mut self, pos: BlockPos) {
        self.command_blocks.retain(|(p, _)| *p != pos);
    }

    pub fn command_block(&self, pos: BlockPos) -> Option<&CommandBlock> {
        self.command_blocks.iter().find(|(p, _)| *p == pos).map(|(_, c)| c)
    }

    pub fn command_block_mut(&mut self, pos: BlockPos) -> Option<&mut CommandBlock> {
        self.command_blocks.iter_mut().find(|(p, _)| *p == pos).map(|(_, c)| c)
    }

    /// Scan a freshly loaded chunk for command-block BEs.
    pub fn register_command_blocks_in_chunk(&mut self, chunk: mc_data::math::ChunkPos) {
        let names = [
            "minecraft:command_block",
            "minecraft:chain_command_block",
            "minecraft:repeating_command_block",
        ];
        let tags: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| {
                        t.get_str("id").is_some_and(|id| {
                            names.contains(&id)
                                || matches!(id, "command_block" | "chain_command_block" | "repeating_command_block")
                        })
                    })
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (p, tag) in tags {
            if self.command_blocks.iter().any(|(q, _)| *q == p) {
                continue;
            }
            self.command_blocks.push((p, CommandBlock::from_nbt(&tag)));
        }
    }

    /// Persist + drop command-block BEs whose chunk is about to unload.
    pub fn unload_command_blocks_in_chunk(&mut self, chunk: mc_data::math::ChunkPos) {
        let going: Vec<(BlockPos, CommandBlock, String)> = self
            .command_blocks
            .iter()
            .filter(|(p, _)| mc_data::math::ChunkPos::new(p.x >> 4, p.z >> 4) == chunk)
            .map(|(p, c)| {
                let id = self
                    .block_entity(*p)
                    .and_then(|t| t.get_str("id").map(|s| s.to_string()))
                    .unwrap_or_else(|| self.block_state(*p).block().name().to_string());
                (*p, c.clone(), id)
            })
            .collect();
        for (p, c, id) in &going {
            self.persist_command_block(*p, c, id);
        }
        self.command_blocks
            .retain(|(p, _)| mc_data::math::ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
    }

    /// Write the BE compound (`CommandBlockEntity.saveAdditional`).
    pub fn persist_command_block(&mut self, pos: BlockPos, c: &CommandBlock, id: &str) {
        let mut tag = self.block_entity(pos).cloned().unwrap_or_default();
        tag.insert("id", Tag::String(id.to_string()));
        tag.insert("x", Tag::Int(pos.x));
        tag.insert("y", Tag::Int(pos.y));
        tag.insert("z", Tag::Int(pos.z));
        let fields = c.to_nbt();
        for (k, v) in fields.iter() {
            tag.insert(k, v.clone());
        }
        self.set_block_entity(pos, tag);
    }
}

/// `CommandBlock.tick` (`CommandBlock`) for a command block whose command is empty (the default of a placed
/// block, which is every block a parity case builds). `execute` with `commandSet` false only zeroes the success count
/// its `executeChain` walk changes nothing for unpowered, non-automatic chain blocks. An AUTO
/// block reschedules itself while powered or automatic, and the tick ends with `updateNeighbourForOutputSignal`
/// . Returns `false` when the block has a command, which the caller must run.
pub fn tick_without_command(server: &mut impl crate::access::LevelAccess, pos: BlockPos) -> bool {
    let state = server.get_block(pos);
    let block = state.block();
    if !is_command_block_name(block.name()) {
        return false;
    }
    // `CommandBlock.tick` has no effect without a block entity (`level.getBlockEntity(pos) instanceof CommandBlockEntity`).
    let Some(cb) = server.world().command_block(pos) else { return true };
    if !cb.command.is_empty() {
        return false;
    }
    let (was_condition_met, powered, auto) = (cb.condition_met, cb.powered, cb.auto);
    let conditional = crate::blocks::prop(state, "conditional") == Some("true");
    match CommandBlock::mode(block.name()) {
        Mode::Auto => {
            //  marks the condition before the branch; the zeroing arm reads the value from before it.
            mark_condition_met(server, pos, state);
            if was_condition_met || conditional {
                set_success_count(server, pos, 0);
            }
            if powered || auto {
                server.schedule_block_tick(pos, block, 1, 0);
            }
        }
        Mode::Redstone => {
            if was_condition_met || conditional {
                set_success_count(server, pos, 0);
            }
        }
        Mode::Sequence => {}
    }
    crate::behavior::update_neighbour_for_output_signal(server, pos, block);
    true
}

/// `CommandBlock.neighborChanged` (`CommandBlock`): `setPoweredAndUpdate`. A rising edge on a
/// block that is neither automatic nor a chain marks its condition and schedules its tick one tick later.
pub fn neighbor_changed(server: &mut impl crate::access::LevelAccess, pos: BlockPos, state: BlockState) {
    let Some(cb) = server.world().command_block(pos) else { return };
    let (was_powered, auto) = (cb.powered, cb.auto);
    let signal = crate::blocks::redstone::has_neighbor_signal(&*server, pos);
    if signal == was_powered {
        return;
    }
    if let Some(cb) = server.world_mut().command_block_mut(pos) {
        cb.powered = signal;
    }
    if !signal || auto || CommandBlock::mode(state.block().name()) == Mode::Sequence {
        return;
    }
    mark_condition_met(server, pos, state);
    server.schedule_block_tick(pos, state.block(), 1, 0);
}

/// `CommandBlockEntity.markConditionMet` (`CommandBlockEntity`): a conditional block takes its condition from
/// the command block behind it (the FACING opposite) and that block's success count; any other block is met.
fn mark_condition_met(server: &mut impl crate::access::LevelAccess, pos: BlockPos, state: BlockState) {
    let condition = if crate::blocks::prop(state, "conditional") == Some("true") {
        let facing = crate::blocks::prop(state, "facing").and_then(crate::blocks::dir::from_name).unwrap_or(crate::blocks::dir::NORTH);
        let behind = crate::neighbor::relative(pos, crate::blocks::dir::opposite(facing));
        is_command_block_name(server.get_block(behind).block().name())
            && server.world().command_block(behind).is_some_and(|c| c.success_count > 0)
    } else {
        true
    };
    if let Some(cb) = server.world_mut().command_block_mut(pos) {
        cb.condition_met = condition;
    }
}

/// `BaseCommandBlock.setSuccessCount` for the block at `pos`.
fn set_success_count(server: &mut impl crate::access::LevelAccess, pos: BlockPos, count: i32) {
    if let Some(cb) = server.world_mut().command_block_mut(pos) {
        cb.success_count = count;
    }
}
