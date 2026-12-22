//! Item durability, the pure half of the server's wear paths.
//!
//! - `ItemStack.hurtAndBreak` (`ItemStack`): `processDurabilityChange` (creative owners and
//!   non-damageable stacks are no-ops, a non-positive amount is not processed), then `applyDamage`: the
//!   `ITEM_DURABILITY_CHANGED` trigger sees the unclamped new damage, `setDamageValue` clamps it to `[0, max]`, and a
//!   stack at `max` is broken: `shrink(1)` and the `onBreak` callback.
//! - `ItemStack.hurtWithoutBreaking` (`ItemStack`): the same roll, but the damage stops one short of `max`.
//! - `Item.mineBlock` (`Item`): a tool takes `damagePerBlock` once per block whose destroy speed is not 0.
//! - `LivingEntity.doHurtEquipment` (`LivingEntity`): every armour piece takes `max(1, damage / 4)`.
//!
//! The server (`gameplay/health.rs`, `gameplay/items.rs`, `gameplay/blocks.rs`) and the parity probe call these, so the
//! rules that decide what breaks and when exist once. `process_amount` is the Unbreaking roll and `apply_damage` /
//! `apply_without_breaking` the write; the server runs its Paper item-damage event between the two.

use crate::attributes::EquipmentSlot;
use crate::enchant::{self, Enchantments, Rand};
use mc_nbt::Compound;

/// The durability state of one stack: `getDamageValue`, `getMaxDamage` and `getCount`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Durability {
    pub damage: i32,
    pub max_damage: i32,
    pub count: i32,
}

impl Durability {
    /// `setDamageValue`: the damage clamped to `[0, max_damage]` (`ItemStack`).
    pub fn with_damage(self, damage: i32) -> Self {
        Self { damage: damage.clamp(0, self.max_damage), ..self }
    }
}

/// Which stack and owner a durability call acts on.
#[derive(Clone, Copy)]
pub struct Wearer<'a> {
    pub item_id: u32,
    pub item_name: &'a str,
    /// The stack's enchantments (the `minecraft:enchantments` component compound).
    pub enchantments: &'a Compound,
    /// `isDamageableItem()`: a maximum durability, no `unbreakable`, a `damage` component.
    pub damageable: bool,
    /// `player.hasInfiniteMaterials()` (creative); `false` for non-player owners.
    pub infinite_materials: bool,
}

/// One durability write. `trigger_damage` is the unclamped value `ITEM_DURABILITY_CHANGED` receives, `None` when
/// nothing was applied; `broke` is `isBroken` before the stack shrinks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HurtOutcome {
    pub stack: Durability,
    pub broke: bool,
    pub trigger_damage: Option<i32>,
}

/// `processDurabilityChange` (`ItemStack`, `EnchantmentHelper`): the amount after Unbreaking.
/// Creative owners and non-damageable stacks take nothing and draw nothing; a non-positive amount is returned as is.
pub fn process_amount(reg: &Enchantments, wearer: Wearer<'_>, amount: i32, rand: &mut dyn Rand) -> i32 {
    if !wearer.damageable || wearer.infinite_materials {
        return 0;
    }
    if amount > 0 {
        enchant::process_durability_change(
            reg,
            wearer.enchantments,
            amount,
            Some(wearer.item_id),
            Some(wearer.item_name),
            rand,
        )
    } else {
        amount
    }
}

/// `applyDamage` (`ItemStack`) for a processed amount: the damage is written, and a stack at its maximum
/// breaks (`shrink(1)`). A zero amount changes nothing.
pub fn apply_damage(stack: Durability, processed: i32) -> HurtOutcome {
    if processed == 0 {
        return HurtOutcome { stack, broke: false, trigger_damage: None };
    }
    let new_damage = stack.damage + processed;
    let applied = stack.with_damage(new_damage);
    let broke = applied.damage >= applied.max_damage;
    let stack = if broke { Durability { count: applied.count - 1, ..applied } } else { applied };
    HurtOutcome { stack, broke, trigger_damage: Some(new_damage) }
}

/// `applyDamage` for `hurtWithoutBreaking` (`ItemStack`): the damage stops one short of the maximum, so
/// the stack is never removed.
pub fn apply_without_breaking(stack: Durability, processed: i32) -> HurtOutcome {
    if processed == 0 {
        return HurtOutcome { stack, broke: false, trigger_damage: None };
    }
    let new_damage = (stack.damage + processed).min(stack.max_damage - 1);
    HurtOutcome { stack: stack.with_damage(new_damage), broke: false, trigger_damage: Some(new_damage) }
}

/// `ItemStack.hurtAndBreak(amount, …)` on `stack` (`ItemStack`).
pub fn hurt_and_break(reg: &Enchantments, stack: Durability, wearer: Wearer<'_>, amount: i32, rand: &mut dyn Rand) -> HurtOutcome {
    apply_damage(stack, process_amount(reg, wearer, amount, rand))
}

/// `ItemStack.hurtWithoutBreaking(amount, player)` (`ItemStack`).
pub fn hurt_without_breaking(reg: &Enchantments, stack: Durability, wearer: Wearer<'_>, amount: i32, rand: &mut dyn Rand) -> HurtOutcome {
    apply_without_breaking(stack, process_amount(reg, wearer, amount, rand))
}

/// `Item.mineBlock`'s durability amount (`Item`): `damage_per_block` when the stack has a tool component
/// (`tool_damage_per_block` is `None` without one) and the block's destroy speed is not 0; otherwise 0.
pub fn mine_block_damage(tool_damage_per_block: Option<i32>, destroy_speed: f32) -> i32 {
    match tool_damage_per_block {
        Some(per_block) if destroy_speed != 0.0 && per_block > 0 => per_block,
        _ => 0,
    }
}

/// The durability one armour piece takes from a hit of `damage` (`doHurtEquipment`, `LivingEntity`):
/// `(int) max(1, damage / 4)`, or 0 when the hit is not positive.
pub fn armor_hit_amount(damage: f32) -> i32 {
    if damage <= 0.0 {
        0
    } else {
        (damage / 4.0).max(1.0) as i32
    }
}

/// The entity event a broken piece broadcasts, keyed by the slot it was in
/// (`LivingEntity.entityEventForEquipmentBreak`, `LivingEntity`).
pub fn equipment_break_event(slot: EquipmentSlot) -> u8 {
    match slot {
        EquipmentSlot::Mainhand => 47,
        EquipmentSlot::Offhand => 48,
        EquipmentSlot::Head => 49,
        EquipmentSlot::Chest => 50,
        EquipmentSlot::Legs => 51,
        EquipmentSlot::Feet => 52,
        _ => 65,
    }
}
