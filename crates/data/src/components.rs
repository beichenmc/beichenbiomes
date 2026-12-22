//! Protocol ids of the `minecraft:data_component_type` registry (Minecraft 26.4.1, protocol 779).
//!
//! Constants are named after the resource path in upper snake case (`minecraft:damage` ->
//! `components::DAMAGE`, `minecraft:cat/variant` -> `components::CAT_VARIANT`). Hot paths use them with
//! `DataComponentPatch::get`/`set`/`remove` instead of resolving a name through the registry on every call.

#![allow(missing_docs)]

pub const CUSTOM_DATA: i32 = 0;
pub const MAX_STACK_SIZE: i32 = 1;
pub const MAX_DAMAGE: i32 = 2;
pub const DAMAGE: i32 = 3;
pub const UNBREAKABLE: i32 = 4;
pub const USE_EFFECTS: i32 = 5;
pub const CUSTOM_NAME: i32 = 6;
pub const MINIMUM_ATTACK_CHARGE: i32 = 7;
pub const DAMAGE_TYPE: i32 = 8;
pub const ITEM_NAME: i32 = 9;
pub const ITEM_MODEL: i32 = 10;
pub const LORE: i32 = 11;
pub const RARITY: i32 = 12;
pub const ENCHANTMENTS: i32 = 13;
pub const CAN_PLACE_ON: i32 = 14;
pub const CAN_BREAK: i32 = 15;
pub const ATTRIBUTE_MODIFIERS: i32 = 16;
pub const CUSTOM_MODEL_DATA: i32 = 17;
pub const TOOLTIP_DISPLAY: i32 = 18;
pub const REPAIR_COST: i32 = 19;
pub const CREATIVE_SLOT_LOCK: i32 = 20;
pub const ENCHANTMENT_GLINT_OVERRIDE: i32 = 21;
pub const INTANGIBLE_PROJECTILE: i32 = 22;
pub const FOOD: i32 = 23;
pub const CONSUMABLE: i32 = 24;
pub const USE_REMAINDER: i32 = 25;
pub const USE_COOLDOWN: i32 = 26;
pub const DAMAGE_RESISTANT: i32 = 27;
pub const TOOL: i32 = 28;
pub const WEAPON: i32 = 29;
pub const ATTACK_RANGE: i32 = 30;
pub const ENCHANTABLE: i32 = 31;
pub const EQUIPPABLE: i32 = 32;
pub const REPAIRABLE: i32 = 33;
pub const GLIDER: i32 = 34;
pub const TOOLTIP_STYLE: i32 = 35;
pub const DEATH_PROTECTION: i32 = 36;
pub const BLOCKS_ATTACKS: i32 = 37;
pub const PIERCING_WEAPON: i32 = 38;
pub const KINETIC_WEAPON: i32 = 39;
pub const ATTACK_ANIMATION: i32 = 40;
pub const INTERACT_ANIMATION: i32 = 41;
pub const ADDITIONAL_TRADE_COST: i32 = 42;
pub const BLOCK_TRANSFORMER: i32 = 43;
pub const VILLAGER_FOOD: i32 = 44;
pub const DISPENSE_BEHAVIOR: i32 = 45;
pub const STORED_ENCHANTMENTS: i32 = 46;
pub const DYE: i32 = 47;
pub const DYED_COLOR: i32 = 48;
pub const MAP_ID: i32 = 49;
pub const MAP_DECORATIONS: i32 = 50;
pub const MAP_POST_PROCESSING: i32 = 51;
pub const CHARGED_PROJECTILES: i32 = 52;
pub const BUNDLE_CONTENTS: i32 = 53;
pub const POTION_CONTENTS: i32 = 54;
pub const POTION_DURATION_SCALE: i32 = 55;
pub const SUSPICIOUS_STEW_EFFECTS: i32 = 56;
pub const WRITABLE_BOOK_CONTENT: i32 = 57;
pub const WRITTEN_BOOK_CONTENT: i32 = 58;
pub const TRIM: i32 = 59;
pub const DEBUG_STICK_STATE: i32 = 60;
pub const ENTITY_DATA: i32 = 61;
pub const BUCKET_ENTITY_DATA: i32 = 62;
pub const BLOCK_ENTITY_DATA: i32 = 63;
pub const INSTRUMENT: i32 = 64;
pub const PROVIDES_TRIM_MATERIAL: i32 = 65;
pub const OMINOUS_BOTTLE_AMPLIFIER: i32 = 66;
pub const JUKEBOX_PLAYABLE: i32 = 67;
pub const PROVIDES_BANNER_PATTERNS: i32 = 68;
pub const RECIPES: i32 = 69;
pub const LODESTONE_TRACKER: i32 = 70;
pub const FIREWORK_EXPLOSION: i32 = 71;
pub const FIREWORKS: i32 = 72;
pub const PROFILE: i32 = 73;
pub const NOTE_BLOCK_SOUND: i32 = 74;
pub const BANNER_PATTERNS: i32 = 75;
pub const BASE_COLOR: i32 = 76;
pub const POT_DECORATIONS: i32 = 77;
pub const CONTAINER: i32 = 78;
pub const BLOCK_STATE: i32 = 79;
pub const BEES: i32 = 80;
pub const SULFUR_CUBE_CONTENT: i32 = 81;
pub const LOCK: i32 = 82;
pub const CONTAINER_LOOT: i32 = 83;
pub const BREAK_SOUND: i32 = 84;
pub const COMPOSTABLE: i32 = 85;
pub const COOKING_FUEL: i32 = 86;
pub const BREWING_FUEL: i32 = 87;
pub const MOB_VISIBILITY: i32 = 88;
pub const VILLAGER_VARIANT: i32 = 89;
pub const WOLF_VARIANT: i32 = 90;
pub const WOLF_SOUND_VARIANT: i32 = 91;
pub const WOLF_COLLAR: i32 = 92;
pub const FOX_VARIANT: i32 = 93;
pub const SALMON_SIZE: i32 = 94;
pub const PARROT_VARIANT: i32 = 95;
pub const TROPICAL_FISH_PATTERN: i32 = 96;
pub const TROPICAL_FISH_BASE_COLOR: i32 = 97;
pub const TROPICAL_FISH_PATTERN_COLOR: i32 = 98;
pub const MOOSHROOM_VARIANT: i32 = 99;
pub const RABBIT_VARIANT: i32 = 100;
pub const PIG_VARIANT: i32 = 101;
pub const PIG_SOUND_VARIANT: i32 = 102;
pub const COW_VARIANT: i32 = 103;
pub const COW_SOUND_VARIANT: i32 = 104;
pub const CHICKEN_VARIANT: i32 = 105;
pub const CHICKEN_SOUND_VARIANT: i32 = 106;
pub const ZOMBIE_NAUTILUS_VARIANT: i32 = 107;
pub const FROG_VARIANT: i32 = 108;
pub const HORSE_VARIANT: i32 = 109;
pub const PAINTING_VARIANT: i32 = 110;
pub const LLAMA_VARIANT: i32 = 111;
pub const AXOLOTL_VARIANT: i32 = 112;
pub const CAT_VARIANT: i32 = 113;
pub const CAT_SOUND_VARIANT: i32 = 114;
pub const CAT_COLLAR: i32 = 115;
pub const SHEEP_COLOR: i32 = 116;
pub const SHULKER_COLOR: i32 = 117;
pub const PROVIDES_POTTERY_PATTERN: i32 = 118;
pub const SIGN_TEXT_FRONT: i32 = 119;
pub const SIGN_TEXT_BACK: i32 = 120;
pub const WAXED: i32 = 121;
pub const CUSHION_COLOR: i32 = 122;
pub const COUNT: usize = 123;
/// Full registry name of component `id` (`"minecraft:damage"` for [`DAMAGE`]), or `None` for an id outside the
/// registry. The registry table is resolved once, so this is an array index.
#[inline]
pub fn name(id: i32) -> Option<&'static str> {
    static TABLE: std::sync::LazyLock<&'static crate::registry::RegistryTable> = std::sync::LazyLock::new(|| {
        crate::registry::registry_table("minecraft:data_component_type").expect("data_component_type registry")
    });
    TABLE.entry_name(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every generated constant is the registry's own id for that name, and the ids are dense.
    #[test]
    fn constants_match_the_registry() {
        assert_eq!(name(DAMAGE), Some("minecraft:damage"));
        assert_eq!(name(MAX_STACK_SIZE), Some("minecraft:max_stack_size"));
        assert_eq!(name(CAT_VARIANT), Some("minecraft:cat/variant"));
        let table = crate::registry::registry_table("minecraft:data_component_type").unwrap();
        assert_eq!(table.entries_by_id.len(), COUNT);
        for (id, full) in table.entries_by_id.iter().enumerate() {
            assert_eq!(name(id as i32), Some(*full));
            assert_eq!(crate::registry::protocol_id("minecraft:data_component_type", full), Some(id as i32));
        }
        assert_eq!(name(COUNT as i32), None);
        assert_eq!(name(-1), None);
    }

    #[test]
    fn well_known_ids_are_pinned() {
        assert_eq!(DAMAGE, 3);
        assert_eq!(KINETIC_WEAPON, 39);
    }
}
