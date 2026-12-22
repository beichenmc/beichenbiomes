//! `hasCorrectToolForDrops` / `isCorrectToolForDrops`.
//!
//! The block-side `requiresCorrectToolForDrops` flag is not extracted into
//! `mc-data`, so we ship a generated table (`assets/requires_correct_tool.txt`)
//! dumped from the live block registry by
//! `tools/extractor/RequiresCorrectToolDump.java` (invoked by
//! `tools/extractor/gen_loot.js`) — the exact set `Blocks` registers
//! (direct `requiresCorrectToolForDrops()` calls plus everything
//! `ofFullCopy`/`ofLegacyCopy` copy).
//!
//! The item side reads the `minecraft:tool` component — either the patch's
//! decoded `DataComponent::Tool` or the item's default components
//! (`ItemRecord::components_snbt`, SNBT of `DataComponentPatch`).

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, OnceLock};

use mc_data::block::BlockState;
use mc_data::item::Item;
use mc_data::tags;
use mc_nbt::{snbt, Tag};
use mc_protocol::item::{DataComponent, HolderSet, ItemStack};

use crate::model::ItemSet;

static REQUIRES_CORRECT_TOOL_STORE: OnceLock<&'static [&'static str]> = OnceLock::new();

pub(crate) fn init() -> Result<(), mc_data::DataError> {
    if REQUIRES_CORRECT_TOOL_STORE.get().is_some() {
        return Ok(());
    }
    let path = mc_data::resolve_asset_path(
        "loot/requires_correct_tool.txt",
        Some("crates/loot/assets/requires_correct_tool.txt"),
    )?;
    let text = std::fs::read_to_string(&path)
        .map_err(|e| mc_data::DataError(format!("read `{}`: {e}", path.display())))?;
    let rows: Vec<&'static str> = text
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| &*Box::leak(l.to_owned().into_boxed_str()))
        .collect();
    let _ = REQUIRES_CORRECT_TOOL_STORE.set(Box::leak(rows.into_boxed_slice()));
    Ok(())
}

/// Blocks whose `BlockBehaviour.Properties` carry `requiresCorrectToolForDrops()`
/// (dumped from the vanilla block registry, 26.2).
static REQUIRES_CORRECT_TOOL: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    if REQUIRES_CORRECT_TOOL_STORE.get().is_none()
        && let Err(e) = init()
    {
        panic!("failed to load requires_correct_tool.txt: {e}");
    }
    REQUIRES_CORRECT_TOOL_STORE
        .get()
        .expect("requires_correct_tool initialized")
        .iter()
        .copied()
        .collect()
});

/// `BlockBehaviour.requiresCorrectToolForDrops()`.
pub fn requires_correct_tool_for_drops(state: BlockState) -> bool {
    REQUIRES_CORRECT_TOOL.contains(state.block().name())
}

/// A parsed `tool` rule from an item's *default* components (SNBT).
struct DefaultRule {
    blocks: ItemSet,
    correct_for_drops: Option<bool>,
    /// `Tool.Rule.speed` (`Optional<Float>`).
    speed: Option<f32>,
}

/// `minecraft:tool` rules per item id, parsed once from `components_snbt`.
static DEFAULT_TOOLS: LazyLock<HashMap<u16, Vec<DefaultRule>>> = LazyLock::new(|| {
    let mut map = HashMap::new();
    for id in 0..Item::count() as u16 {
        let item = Item(id);
        let Some(snbt_text) = item.components_snbt() else { continue };
        let Ok(tag) = snbt::parse(snbt_text) else { continue };
        let Some(root) = tag.as_compound() else { continue };
        let Some(tool) = root.get("minecraft:tool").and_then(Tag::as_compound) else {
            continue;
        };
        let Some(rules) = tool.get("rules").and_then(Tag::as_list) else {
            continue;
        };
        let mut parsed = Vec::new();
        for r in rules.iter() {
            let Some(rc) = r.as_compound() else { continue };
            let Some(blocks_tag) = rc.get("blocks") else { continue };
            let blocks = match blocks_tag {
                Tag::String(s) => {
                    if let Some(tag) = s.strip_prefix('#') {
                        ItemSet::Tag(if tag.contains(':') {
                            tag.to_string()
                        } else {
                            format!("minecraft:{tag}")
                        })
                    } else {
                        ItemSet::Names(vec![if s.contains(':') {
                            s.clone()
                        } else {
                            format!("minecraft:{s}")
                        }])
                    }
                }
                Tag::List(l) => ItemSet::Names(
                    l.iter()
                        .filter_map(Tag::as_str)
                        .map(|s| {
                            if s.contains(':') {
                                s.to_string()
                            } else {
                                format!("minecraft:{s}")
                            }
                        })
                        .collect(),
                ),
                _ => continue,
            };
            let correct_for_drops = rc
                .get("correct_for_drops")
                .and_then(Tag::as_f64)
                .map(|v| v != 0.0);
            let speed = rc.get("speed").and_then(Tag::as_f64).map(|v| v as f32);
            parsed.push(DefaultRule { blocks, correct_for_drops, speed });
        }
        if !parsed.is_empty() {
            map.insert(id, parsed);
        }
    }
    map
});

/// `state.is(holderSet)` for a `HolderSet` of blocks.
fn state_in_holder_set(set: &HolderSet, state: BlockState) -> bool {
    match set {
        HolderSet::NamedTag(tag) => {
            tags::block_contains(&tag.to_string(), state.block().0)
        }
        // `holderSet` elements are plain registry ids (`holderRegistry`).
        HolderSet::Direct(ids) => ids.iter().any(|h| *h == state.block().0 as i32),
    }
}

fn item_set_has_block(set: &ItemSet, state: BlockState) -> bool {
    match set {
        ItemSet::Tag(tag) => tags::block_contains(tag, state.block().0),
        ItemSet::Names(names) => names.iter().any(|n| n == state.block().name()),
    }
}

/// `ItemStack.isCorrectToolForDrops` → `Item.isCorrectToolForDrops`:
/// `tool != null && tool.isCorrectForDrops(state)` — first rule matching the
/// state's block decides; absent `correct_for_drops` rules are skipped; no
/// match → `false`.
pub fn is_correct_tool_for_drops(tool: &ItemStack, state: BlockState) -> bool {
    // patch-added component wins over defaults; patch-removed means "no tool".
    if let Some(DataComponent::Tool(t)) = tool.patch.get(mc_data::components::TOOL) {
        for rule in &t.rules {
            if let Some(correct) = rule.correct_for_drops {
                if state_in_holder_set(&rule.blocks, state) {
                    return correct;
                }
            }
        }
        return false;
    }
    // components can be removed by the patch
    if let Some(id) = mc_protocol::item::component_id("minecraft:tool") {
        if tool.patch.removed().contains(&id) {
            return false;
        }
    }
    let Some(rules) = DEFAULT_TOOLS.get(&tool.item.0) else {
        return false;
    };
    for rule in rules {
        if let Some(correct) = rule.correct_for_drops {
            if item_set_has_block(&rule.blocks, state) {
                return correct;
            }
        }
    }
    false
}

/// `Player.hasCorrectToolForDrops`:
/// `!state.requiresCorrectToolForDrops() || stack.isCorrectToolForDrops(state)`.
/// `None` = the empty hand / `ItemStack.EMPTY` (no `tool` component → false).
pub fn has_correct_tool_for_drops(state: BlockState, tool: Option<&ItemStack>) -> bool {
    !requires_correct_tool_for_drops(state)
        || tool.is_some_and(|t| is_correct_tool_for_drops(t, state))
}

/// `Item.getDestroySpeed` → `Tool.getMiningSpeed`
/// the first rule that both carries a `speed` and
/// matches the state wins; otherwise the component's `default_mining_speed`
/// (codec default 1.0). A stack without a `tool` component mines at 1.0.
pub fn tool_mining_speed(tool: &ItemStack, state: BlockState) -> f32 {
    if let Some(DataComponent::Tool(t)) = tool.patch.get(mc_data::components::TOOL) {
        for rule in &t.rules {
            if let Some(speed) = rule.speed {
                if state_in_holder_set(&rule.blocks, state) {
                    return speed;
                }
            }
        }
        return t.default_mining_speed;
    }
    if let Some(id) = mc_protocol::item::component_id("minecraft:tool") {
        if tool.patch.removed().contains(&id) {
            return 1.0;
        }
    }
    let Some(rules) = DEFAULT_TOOLS.get(&tool.item.0) else {
        return 1.0;
    };
    for rule in rules {
        if let Some(speed) = rule.speed {
            if item_set_has_block(&rule.blocks, state) {
                return speed;
            }
        }
    }
    default_mining_speed(tool.item)
}

/// `Tool.defaultMiningSpeed` of `item`'s default `minecraft:tool` component
/// (codec default 1.0).
fn default_mining_speed(item: Item) -> f32 {
    static DEFAULT_SPEED: LazyLock<HashMap<u16, f32>> = LazyLock::new(|| {
        let mut map = HashMap::new();
        for id in 0..Item::count() as u16 {
            let Some(text) = Item(id).components_snbt() else { continue };
            let Ok(tag) = snbt::parse(text) else { continue };
            let Some(t) = tag
                .as_compound()
                .and_then(|r| r.get("minecraft:tool"))
                .and_then(Tag::as_compound)
            else {
                continue;
            };
            let speed = t
                .get("default_mining_speed")
                .and_then(Tag::as_f64)
                .map(|v| v as f32)
                .unwrap_or(1.0);
            map.insert(id, speed);
        }
        map
    });
    DEFAULT_SPEED.get(&item.0).copied().unwrap_or(1.0)
}

/// `Tool.damagePerBlock` of `tool`'s `minecraft:tool` component
/// (codec default 1), or `None` when the stack
/// has no tool component (`Item.mineBlock`'s `tool == null` early-out). The patch wins over the item's default components;
/// a patch-removed component means "no tool".
pub fn tool_damage_per_block(tool: &ItemStack) -> Option<i32> {
    if let Some(DataComponent::Tool(t)) = tool.patch.get(mc_data::components::TOOL) {
        return Some(t.damage_per_block);
    }
    if let Some(id) = mc_protocol::item::component_id("minecraft:tool") {
        if tool.patch.removed().contains(&id) {
            return None;
        }
    }
    static DEFAULT_DAMAGE: LazyLock<HashMap<u16, i32>> = LazyLock::new(|| {
        let mut map = HashMap::new();
        for id in 0..Item::count() as u16 {
            let Some(text) = Item(id).components_snbt() else { continue };
            let Ok(tag) = snbt::parse(text) else { continue };
            let Some(t) = tag.as_compound().and_then(|r| r.get("minecraft:tool")).and_then(Tag::as_compound)
            else {
                continue;
            };
            let damage = t.get("damage_per_block").and_then(Tag::as_f64).map(|v| v as i32).unwrap_or(1);
            map.insert(id, damage);
        }
        map
    });
    DEFAULT_DAMAGE.get(&tool.item.0).copied()
}

/// `Tool.canDestroyBlocksInCreative` of `tool`'s `minecraft:tool` component
/// (codec default `true`). The patch wins over the item's default components;
/// a patch-removed component defaults to `true`.
pub fn can_destroy_blocks_in_creative(tool: &ItemStack) -> bool {
    if let Some(DataComponent::Tool(t)) = tool.patch.get(mc_data::components::TOOL) {
        return t.can_destroy_blocks_in_creative;
    }
    if tool.patch.removed().contains(&mc_data::components::TOOL) {
        return true;
    }
    static DEFAULT_CREATIVE_BREAK: LazyLock<HashMap<u16, bool>> = LazyLock::new(|| {
        let mut map = HashMap::new();
        for id in 0..Item::count() as u16 {
            let Some(text) = Item(id).components_snbt() else { continue };
            let Ok(tag) = snbt::parse(text) else { continue };
            let Some(t) = tag
                .as_compound()
                .and_then(|r| r.get("minecraft:tool"))
                .and_then(Tag::as_compound)
            else {
                continue;
            };
            let allowed = match t.get("can_destroy_blocks_in_creative") {
                Some(Tag::Byte(b)) => *b != 0,
                Some(Tag::Int(i)) => *i != 0,
                Some(Tag::Short(s)) => *s != 0,
                _ => true,
            };
            map.insert(id, allowed);
        }
        map
    });
    DEFAULT_CREATIVE_BREAK.get(&tool.item.0).copied().unwrap_or(true)
}
