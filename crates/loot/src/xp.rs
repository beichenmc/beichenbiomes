//! `getBaseExperienceReward` — the XP a mob drops when killed.
//!
//! Ported from `LivingEntity`,
//! `Mob`, `Animal`, `AgeableWaterCreature`
//! (`WaterAnimal`), `Chicken`, `Slime` and `MagmaCube` (each `setSize` assigns
//! `xpReward`), `Zombie`, `Hoglin`
//! (`Piglin`), `Player` plus every constructor
//! `this.xpReward = N` assignment (`Monster` default 5, `Blaze` 10,
//! `Breeze` 10, `Creaking` 0, `Endermite` 3, `Ghast` 5, `Guardian` 10,
//! `Hoglin` 5/3, `Evoker` 10, `Illusioner` 5, `Phantom` 5, `Piglin` 5,
//! `PiglinBrute` 20, `Ravager` 20, `Shulker` 5, `Slime` size, `Vex` 3,
//! `Warden` 5, `Zoglin` 5, `WitherBoss` 50).
//!
//! XP here is the *base* reward — `EnchantmentHelper.processMobExperience`
//! (the `minecraft:mob_experience` enchantment effect) is out of scope, and
//! the End dimension's dragon-death shower is handled by `EnderDragonFight`,
//! not by `EnderDragon.getBaseExperienceReward` (which is the `LivingEntity`
//! default 0).

use crate::eval::LootContext;
use crate::enchantment_level;
use crate::EquippedItem;

/// `Mob.getBaseExperienceReward` base values by entity type name, or `None`
/// when the class never assigns `xpReward` (LivingEntity default 0 — allay,
/// bat, iron/snow/copper golem, mannequin, armor stand, villager, wandering
/// trader, ender dragon).
///
/// `Zombie`, `Slime`, `Chicken`, `Hoglin`, `Piglin`, `Player` and the
/// `Animal`/`WaterAnimal` families have behavior beyond a plain constant and
/// are handled in [`base_experience_reward`] directly.
fn mob_xp(entity_type: &str) -> Option<MobXp> {
    use MobXp::*;
    Some(match entity_type {
        // `Animal.getBaseExperienceReward` (Animal)
        // and `WaterAnimal`/`AgeableWaterCreature` (WaterAnimal):
        // `1 + random.nextInt(3)` — no equipment bonus.
        "minecraft:armadillo" | "minecraft:axolotl" | "minecraft:bee" | "minecraft:camel"
        | "minecraft:camel_husk" | "minecraft:cat" | "minecraft:cow" | "minecraft:donkey"
        | "minecraft:fox" | "minecraft:frog" | "minecraft:goat" | "minecraft:happy_ghast"
        | "minecraft:horse" | "minecraft:llama" | "minecraft:mooshroom" | "minecraft:mule"
        | "minecraft:nautilus" | "minecraft:ocelot" | "minecraft:panda" | "minecraft:parrot"
        | "minecraft:pig" | "minecraft:polar_bear" | "minecraft:rabbit"
        | "minecraft:sheep" | "minecraft:skeleton_horse" | "minecraft:sniffer"
        | "minecraft:strider" | "minecraft:trader_llama" | "minecraft:turtle"
        | "minecraft:wolf" | "minecraft:zombie_horse" | "minecraft:zombie_nautilus"
        | "minecraft:cod" | "minecraft:dolphin" | "minecraft:glow_squid"
        | "minecraft:pufferfish" | "minecraft:salmon" | "minecraft:squid"
        | "minecraft:tadpole" | "minecraft:tropical_fish" => Animal,

        // `Slime.getBaseExperienceReward` = `Mob`'s with `xpReward` = `actualSize` (Slime sets it in `setSize`;
        // `MagmaCube` is an `AbstractCubeMob`, not a `Slime`, and sets its own at MagmaCube).
        "minecraft:slime" | "minecraft:magma_cube" => SlimeSize,

        // `SulfurCube.getBaseExperienceReward` (`SulfurCube`):
        // `isBaby() ? 0 : 1 + random.nextInt(2)` — no equipment bonus.
        "minecraft:sulfur_cube" => SulfurCube,

        // `Zombie.getBaseExperienceReward` (Zombie): baby first
        // doubles `xpReward` (5 → `(int)(5 * 2.5)` = 12), then `Mob`'s.
        "minecraft:zombie" | "minecraft:husk" | "minecraft:drowned" | "minecraft:frostbite"
        | "minecraft:zombie_villager" | "minecraft:zombified_piglin" => Zombie,

        // `Chicken.getBaseExperienceReward` (Chicken): jockeys give a
        // flat 10, otherwise `Animal`'s 1+rand(3).
        "minecraft:chicken" => Chicken,

        // `Hoglin.getBaseExperienceReward` returns `xpReward` directly — no
        // equipment bonus: 5 adult, 3 baby (Hoglin, 234).
        "minecraft:hoglin" => Fixed { adult: 5, baby: Some(3) },
        // `Piglin.getBaseExperienceReward` = `xpReward` (Piglin) — no
        // bonus. `PiglinBrute` uses `Mob`'s (20 + bonus).
        "minecraft:piglin" => Fixed { adult: 5, baby: None },

        // Mob-family constants (constructor `xpReward = N`, then `Mob`'s).
        "minecraft:blaze" => Mob(10),
        "minecraft:breeze" => Mob(10),
        "minecraft:creaking" => Mob(0),
        "minecraft:endermite" => Mob(3),
        "minecraft:evoker" => Mob(10),
        "minecraft:ghast" => Mob(5),
        "minecraft:giant" => Mob(5),
        "minecraft:guardian" | "minecraft:elder_guardian" => Mob(10),
        "minecraft:illusioner" => Mob(5),
        "minecraft:phantom" => Mob(5),
        "minecraft:piglin_brute" => Mob(20),
        "minecraft:ravager" => Mob(20),
        "minecraft:shulker" => Mob(5),
        "minecraft:vex" => Mob(3),
        "minecraft:warden" => Mob(5),
        "minecraft:wither" => Mob(50),
        "minecraft:zoglin" => Mob(5),
        // `Monster` default (Monster) — overwritten by the constants
        // above where set.
        "minecraft:bogged" | "minecraft:cave_spider" | "minecraft:creeper"
        | "minecraft:enderman" | "minecraft:parched" | "minecraft:pillager"
        | "minecraft:silverfish" | "minecraft:skeleton" | "minecraft:spider"
        | "minecraft:stray" | "minecraft:vindicator" | "minecraft:witch"
        | "minecraft:wither_skeleton" => Mob(5),

        // `minecraft:player` is special (Player.getBaseExperienceReward).
        "minecraft:player" => return Some(MobXp::Player),

        // Everything else keeps LivingEntity's 0 (armor stands, golems, the
        // dragon — `EnderDragonFight` awards its XP separately — villagers,
        // bats, allays, mannequins).
        _ => return None,
    })
}

enum MobXp {
    Animal,
    SlimeSize,
    /// `SulfurCube.getBaseExperienceReward` (`SulfurCube`).
    SulfurCube,
    Zombie,
    Chicken,
    Player,
    Fixed { adult: i32, baby: Option<i32> },
    Mob(i32),
}

/// `LivingEntity.shouldDropExperience` as `LivingEntity.dropExperience` reads it
/// (`LivingEntity`: `!wasExperienceConsumed() && (isAlwaysExperienceDropper() ||
/// lastHurtByPlayerMemoryTime > 0 && shouldDropExperience() && MOB_DROPS)`). The caller owns the
/// player-kill, `mob_drops` and consumed checks; this is the per-class override.
///
/// `LivingEntity` returns `!isBaby()` (`LivingEntity`), so a baby animal, a baby
/// piglin or a baby sulfur cube drops nothing. `Monster` returns true (`Monster`), and so does `Hoglin`
/// (`Hoglin`): a baby zombie family member, piglin, piglin brute or hoglin keeps its XP. `AbstractPiglin`
/// extends `Monster` (`AbstractPiglin`). Every other `Monster` is never a baby, so only the babyable ones need listing.
pub fn should_drop_experience(entity_type: &str, is_baby: bool) -> bool {
    match entity_type {
        "minecraft:tadpole" => false,
        "minecraft:zombie"
        | "minecraft:husk"
        | "minecraft:drowned"
        | "minecraft:frostbite"
        | "minecraft:zombie_villager"
        | "minecraft:zombified_piglin"
        | "minecraft:hoglin"
        | "minecraft:piglin"
        | "minecraft:piglin_brute" => true,
        _ => !is_baby,
    }
}

/// `LivingEntity.getExperienceReward(level, killer)`'s `getBaseExperienceReward` half.
///
/// `entity_type` is the mob's type name (`minecraft:zombie`); the per-entity
/// state (`is_baby`, `slime_size`, equipment, player level) is read from
/// `ctx.this_entity`, matching what the server has on the entity at death.
///
/// `next_int(bound)` is the mob's `RandomSource.nextInt(bound)` (`[0, bound)`), called in vanilla
/// order: the `Mob` equipment bonus draws `1 + nextInt(3)` per equipped slot, and the animal and
/// chicken rolls draw `1 + nextInt(3)`, the sulfur cube `1 + nextInt(2)`.
///
/// The `Mob.getBaseExperienceReward` equipment bonus adds `1 + nextInt(3)` per
/// non-empty slot whose `dropChances.byEquipment(slot) <= 1.0F`, iterating
/// `EquipmentSlot.VALUES` (mainhand, offhand, feet, legs, chest, head, body —
/// `canIncreaseExperience` excludes the saddle).
pub fn base_experience_reward(entity_type: &str, ctx: &LootContext<'_>, next_int: &mut impl FnMut(i32) -> i32) -> i32 {
    let info = ctx.this_entity;
    // Accept bare paths (`zombie`) like the loot tables do for resource names.
    let normalized;
    let entity_type = if entity_type.contains(':') {
        entity_type
    } else {
        normalized = format!("minecraft:{entity_type}");
        &normalized
    };
    match mob_xp(entity_type) {
        None => 0,
        Some(MobXp::Animal) => 1 + next_int(3),
        Some(MobXp::SlimeSize) => mob_base_with_bonus(info.and_then(|e| e.slime_size).unwrap_or(1), info.map(|e| &e.equipment), next_int),
        // `SulfurCube.getBaseExperienceReward` (`SulfurCube`).
        Some(MobXp::SulfurCube) => {
            if info.is_some_and(|e| e.flags.is_baby) {
                0
            } else {
                1 + next_int(2)
            }
        }
        Some(MobXp::Chicken) => {
            if info.is_some_and(|e| e.is_jockey) {
                10
            } else {
                1 + next_int(3)
            }
        }
        // Player.getBaseExperienceReward (Player):
        // `!keepInventory && !spectator ? min(experienceLevel * 7, 100) : 0`.
        Some(MobXp::Player) => {
            if ctx.keep_inventory || info.is_some_and(|e| e.spectator) {
                0
            } else {
                (info.map_or(0, |e| e.xp_level) * 7).min(100)
            }
        }
        Some(MobXp::Fixed { adult, baby }) => {
            if baby.is_some() && info.is_some_and(|e| e.flags.is_baby) {
                baby.unwrap()
            } else {
                adult
            }
        }
        Some(MobXp::Zombie) => {
            // Zombie — the baby doubling mutates `xpReward`
            // first, then delegates to `Mob.getBaseExperienceReward`, whose
            // >0 guard re-reads it; `(int)(5 * 2.5)` truncates to 12.
            let base = if info.is_some_and(|e| e.flags.is_baby) {
                (5.0 * 2.5) as i32
            } else {
                5
            };
            mob_base_with_bonus(base, info.map(|e| &e.equipment), next_int)
        }
        Some(MobXp::Mob(base)) => mob_base_with_bonus(base, info.map(|e| &e.equipment), next_int),
    }
}

/// `Mob.getBaseExperienceReward` (Mob): a positive base gains
/// `1 + nextInt(3)` per equipped, non-kept slot.
fn mob_base_with_bonus(base: i32, equipment: Option<&crate::EntityEquipment<'_>>, next_int: &mut impl FnMut(i32) -> i32) -> i32 {
    if base <= 0 {
        return base;
    }
    let mut result = base;
    if let Some(eq) = equipment {
        // EquipmentSlot.VALUES order, `canIncreaseExperience()` = all but
        // SADDLE.
        for slot in [
            &eq.mainhand,
            &eq.offhand,
            &eq.feet,
            &eq.legs,
            &eq.chest,
            &eq.head,
            &eq.body,
        ] {
            if let Some(EquippedItem { stack, drop_chance }) = slot {
                if !stack.is_empty() && *drop_chance <= 1.0 {
                    result += 1 + next_int(3);
                }
            }
        }
    }
    result
}

/// `EnchantmentHelper.processBlockExperience`
/// (`EnchantmentHelper`) — the block-XP amount after
/// enchantment effects: `MutableFloat modifiedAmount = new
/// MutableFloat(amount)`, then for every `(enchantment, level)` pair of
/// `ItemEnchantments` on `itemStack` (`runIterationOnItem`,
/// `EnchantmentHelper` — the `ENCHANTMENTS` component only;
/// `stored_enchantments` never apply) `modifyBlockExperience`
/// (`Enchantment`) applies that enchantment's
/// `minecraft:block_experience` `EnchantmentValueEffect`s via
/// `modifyItemFilteredCount` (`Enchantment`), and
/// `MutableFloat.intValue()` returns `(int) value` — truncation toward
/// zero (Apache commons-lang3 `MutableFloat`).
///
/// Of the 26.1.2 vanilla enchantments only `silk_touch` carries the
/// component (`generated/data/minecraft/enchantment/silk_touch.json`:
/// `{"minecraft:block_experience":[{"effect":{"type":"minecraft:set",
/// "value":0.0}}]}` — unconditional, so the `ConditionalEffect` filter
/// always passes), and it is `SetValue` (`SetValue`:
/// `value.calculate(enchantmentLevel)`, a constant 0.0 at every level) —
/// so the exact composition for vanilla data is: silk touch sets the
/// amount to 0, anything else leaves it untouched.
pub fn process_block_experience(tool: Option<&mc_protocol::item::ItemStack>, amount: i32) -> i32 {
    let mut amount = amount as f32;
    if let Some(tool) = tool {
        if !tool.is_empty() && enchantment_level(tool, "minecraft:silk_touch") > 0 {
            // SetValue.process: constant 0.0 at any enchantment level.
            amount = 0.0;
        }
    }
    amount as i32
}
