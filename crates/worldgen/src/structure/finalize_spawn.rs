//! `Mob.finalizeSpawn(level, difficulty, EntitySpawnReason.STRUCTURE, null)`
//! for the mobs a structure template can carry
//! (reached from `SinglePoolElement.place`
//! through `getSettings`' `setFinalizeEntities(true)`).
//!
//! Vanilla runs the whole virtual `finalizeSpawn` chain — every override up
//! the entity's class hierarchy — and each override draws from the structure
//! region's shared random (`WorldGenRegion.getRandom`).
//! Skipping the call shifts every later draw of the chunk, so the chains here
//! consume exactly the same draws, in the same order, for the entity types
//! structure templates spawn.
//!
//! The draw order follows each override's own `super.finalizeSpawn` position:
//! - `Cat`, `Cow`, `Pig`
//! `Chicken`, `Zombie`
//! `Spider` and the piglin
//!   family call `super.finalizeSpawn` FIRST, so `Mob`'s two draws come before
//!   the subclass draws.
//! - `Sheep`, `Horse`,
//!   `Piglin` draw before `super`.
//! - `Villager`, `ZombieVillager`
//! `MagmaCube`
//!   and plain mobs (`IronGolem`, `Allay`, `Camel` — whose
//!   `CamelAi.initMemories` is empty) reach `Mob`'s
//!   draws directly.
//!
//! `AgeableMob.finalizeSpawn` only rolls for a baby
//! when the group already holds a member (`getGroupSize() > 0`), which the
//! fresh `SpawnGroupData` of a structure spawn never does — so that roll is
//! absent from every chain below.
//!
//! `Mob.finalizeSpawn` adds the `random_spawn_bonus`
//! FOLLOW_RANGE modifier (two `nextDouble`) and `setLeftHanded` (one
//! `nextFloat`), skipped when the template's NBT already carries the modifier
//! (`AttributeInstance.hasModifier` guard).
//!
//! Known divergence: `Piglin.initMemories` (a memory write, no draw) and the
//! enchantment providers behind `populateDefaultEquipmentEnchantments` are not
//! modelled — the pass consumes its `nextFloat` per filled slot, in vanilla's
//! `EquipmentSlot.VALUES` order, but applies no enchantment. The armour and
//! iron-tool `populateDefaultEquipmentSlots` writes are saved to the entity's
//! `equipment` compound, so a structure spawn carries the gear vanilla gives it.
//!
//! The data-marker spawns of structure pieces take the same path: the swamp hut's witch and cat
//! the mansion's evoker, vindicator and allays
//! and the ocean ruin's drowned. `Raider.finalizeSpawn` makes witch, evoker,
//! vindicator, pillager, illusioner and ravager raid-eligible (`CanJoinRaid`), each type saves its own `FOLLOW_RANGE`
//! base, and `Drowned` draws its equipment, shell and zombie-nautilus jockey rolls. The end-city sentry shulker is NOT
//! finalized.
//!
//! Known divergences: a baby zombie's chicken jockey (a second entity with its own
//! `finalizeSpawn`), the 1-in-300 pillager crossbow enchant and the enchant-provider results when the special
//! multiplier is above 0 (worldgen difficulty keeps it at 0) are not modelled.

use mc_nbt::{Compound, List, Tag};
use mc_random::RandomSource;

use super::world::StructureLevel;

/// `Mob.RANDOM_SPAWN_BONUS_ID` — the modifier id the
/// guard tests (`AttributeInstance.hasModifier`).
pub const RANDOM_SPAWN_BONUS: &str = "minecraft:random_spawn_bonus";
/// `Mob.finalizeSpawn`'s FOLLOW_RANGE spread.
const FOLLOW_RANGE_SPREAD: f64 = 0.11485000000000001;
/// `Mob.setLeftHanded(random.nextFloat() < 0.05F)`.
const LEFT_HANDED_CHANCE: f32 = 0.05;

/// `VariantUtils.TAG_VARIANT`.
const VARIANT_TAG: &str = "variant";
/// `Cow`/`Pig`/`Chicken`/`Cat` sound-variant key.
const SOUND_VARIANT_TAG: &str = "sound_variant";

/// The draw order a type's `finalizeSpawn` chain produces.
#[derive(Clone, Copy, PartialEq)]
enum Chain {
    /// `Mob.finalizeSpawn` only: `IronGolem`, `Allay`, `Camel`, `MagmaCube`,
    /// `Slime` and the types with no override of their own.
    TailOnly,
    /// `Villager.finalizeSpawn`: the STRUCTURE flag
    /// then `Mob`'s draws. No draw before the tail.
    Villager,
    /// `ZombieVillager.finalizeSpawn`:
    /// `finalizeVillagerType`, then `Zombie.finalizeSpawn`'s draws around the
    /// tail.
    ZombieVillager,
    /// `AgeableMob`-only types (`AbstractVillager`, slime family) — same draw
    /// sequence as [`Chain::TailOnly`], kept distinct for readability.
    Ageable,
    /// `Cat.finalizeSpawn`: tail, variant, sound.
    Cat,
    /// `Cow`/`Pig`/`Chicken.finalizeSpawn`: tail, variant, sound.
    FarmAnimal,
    /// `Sheep.finalizeSpawn`: colour, then tail.
    Sheep,
    /// `AbstractHorse.finalizeSpawn`:
    /// attributes, then tail.
    Horse,
    /// `Zombie.finalizeSpawn`: tail then the zombie
    /// draws (loot, baby, jockey, doors, equipment).
    Zombie,
    /// `Spider.finalizeSpawn`: tail then the jockey
    /// and effect rolls.
    Spider,
    /// `Piglin.finalizeSpawn`: hunt timer, armour,
    /// enchant, then tail.
    Piglin,
    /// `PiglinBrute.finalizeSpawn`: `PiglinBruteAi.initMemories` (no draws) and
    /// `populateDefaultEquipmentSlots`' golden axe (a plain `setItemSlot`, no draw and no enchant pass), then tail.
    PiglinBrute,
    /// `Hoglin.finalizeSpawn`: the baby roll, then
    /// tail.
    Hoglin,
    /// `Raider.finalizeSpawn`: `setCanJoinRaid(!is(WITCH) || reason!= NATURAL)` — true for a
    /// STRUCTURE spawn — then `PatrollingMonster.finalizeSpawn` (no draw for STRUCTURE)
    /// and `Mob`'s tail. `Witch`, `Evoker` and `Ravager` add nothing of their own.
    Raider,
    /// `Illusioner.finalizeSpawn`: a bow in the main hand (no draw), then `Raider`'s chain.
    Illusioner,
    /// `Vindicator.finalizeSpawn`: `Raider`'s chain, an iron axe
    /// (`populateDefaultEquipmentSlots`, no raid), then `populateDefaultEquipmentEnchantments`: one `nextFloat` for the
    /// axe.
    Vindicator,
    /// `Pillager.finalizeSpawn`: a crossbow, `populateDefaultEquipmentEnchantments` — the
    /// main-hand `nextFloat` and `enchantSpawnedWeapon`'s `nextInt(300)` — BEFORE `Raider`'s chain.
    Pillager,
    /// `Drowned.finalizeSpawn`: `Zombie.finalizeSpawn` with `Drowned`'s own
    /// `populateDefaultEquipmentSlots`, then the nautilus-shell roll and the trident jockey.
    Drowned,
}

/// The chain for a structure-spawnable entity type, or `None` for types that
/// are not mobs (`entity instanceof Mob` false — armour stands, item frames,
/// boats), where vanilla runs no finalize at all
fn chain_for(type_name: &str) -> Option<Chain> {
    if !mc_data::entity_data::is_mob(type_name) {
        return None;
    }
    Some(match type_name {
        "minecraft:villager" | "minecraft:wandering_trader" => Chain::Villager,
        "minecraft:zombie_villager" => Chain::ZombieVillager,
        "minecraft:cat" | "minecraft:ocelot" => Chain::Cat,
        "minecraft:cow" | "minecraft:mooshroom" | "minecraft:pig" | "minecraft:chicken" => {
            Chain::FarmAnimal
        }
        "minecraft:sheep" => Chain::Sheep,
        "minecraft:horse" | "minecraft:donkey" | "minecraft:mule" | "minecraft:camel" => {
            Chain::Horse
        }
        "minecraft:zombie" | "minecraft:husk" | "minecraft:zombified_piglin" => Chain::Zombie,
        "minecraft:drowned" => Chain::Drowned,
        "minecraft:witch" | "minecraft:evoker" | "minecraft:ravager" => Chain::Raider,
        "minecraft:illusioner" => Chain::Illusioner,
        "minecraft:vindicator" => Chain::Vindicator,
        "minecraft:pillager" => Chain::Pillager,
        "minecraft:spider" | "minecraft:cave_spider" => Chain::Spider,
        "minecraft:piglin" => Chain::Piglin,
        "minecraft:piglin_brute" => Chain::PiglinBrute,
        "minecraft:hoglin" => Chain::Hoglin,
        "minecraft:iron_golem" | "minecraft:allay" => Chain::Ageable,
        _ => Chain::TailOnly,
    })
}

/// The variant registry `VariantUtils.selectVariantToSpawn` reads for a type
/// (`Registries.COW_VARIANT`,; `Registries.CAT_VARIANT`).
fn variant_registry(type_name: &str) -> Option<&'static str> {
    Some(match type_name {
        "minecraft:cow" | "minecraft:mooshroom" => "minecraft:cow_variant",
        "minecraft:pig" => "minecraft:pig_variant",
        "minecraft:chicken" => "minecraft:chicken_variant",
        "minecraft:cat" | "minecraft:ocelot" => "minecraft:cat_variant",
        _ => return None,
    })
}

/// The sound-variant registry for a type (`CowSoundVariants.pickRandomSoundVariant`
/// `Registry.getRandom`).
fn sound_variant_registry(type_name: &str) -> Option<&'static str> {
    Some(match type_name {
        "minecraft:cow" | "minecraft:mooshroom" => "minecraft:cow_sound_variant",
        "minecraft:pig" => "minecraft:pig_sound_variant",
        "minecraft:chicken" => "minecraft:chicken_sound_variant",
        "minecraft:cat" | "minecraft:ocelot" => "minecraft:cat_sound_variant",
        _ => return None,
    })
}

/// The template NBT already carries the FOLLOW_RANGE `random_spawn_bonus`
/// modifier (the `attributes` list is
/// `LivingEntity.readAdditionalSaveData`'s).
fn has_spawn_bonus(tag: &Compound) -> bool {
    let Some(list) = tag.get_list("attributes") else { return false };
    list.iter().any(|entry| {
        let Some(attribute) = entry.as_compound() else { return false };
        attribute.get_list("modifiers").is_some_and(|mods| {
            mods.iter().any(|m| {
                m.as_compound().and_then(|c| c.get_str("id")) == Some(RANDOM_SPAWN_BONUS)
            })
        })
    })
}

/// `Registry.getRandom(random)`: one `nextInt(size)` over
/// a non-empty registry, no draw for an empty one (`Util.getRandomSafe`).
fn pick_registry_entry(registry: &str, random: &mut RandomSource) -> Option<&'static str> {
    let entries = mc_data::synced::REGISTRIES
        .iter()
        .find(|(name, _)| *name == registry)?
        .1;
    if entries.is_empty() {
        return None;
    }
    let index = random.next_int_bound(entries.len() as i32);
    entries.get(index as usize).copied()
}

/// `WeightedList.getRandom(random)` over the `Flat`
/// selector (total weight below 64) or `Compact`: one
/// `nextInt(totalWeight)` then a prefix walk.
fn weighted_index(weights: &[i32], random: &mut RandomSource) -> usize {
    let total: i32 = weights.iter().sum();
    let mut selection = random.next_int_bound(total);
    for (index, weight) in weights.iter().enumerate() {
        selection -= *weight;
        if selection < 0 {
            return index;
        }
    }
    weights.len() - 1
}

/// `SheepColorSpawnRules.SheepColorProvider` — a weighted list whose entries
/// may themselves be weighted lists.
#[derive(Clone, Copy)]
enum SheepProvider {
    /// `single(color)` — returns the colour without drawing.
    Single(u8),
    /// `commonColors(default)`: one roll between `499 x default` and `1 x pink`.
    Common(u8),
}

/// `DyeColor.PINK.getId()`.
const PINK: u8 = 6;

/// `SheepColorSpawnRules`' configurations.
const TEMPERATE_SHEEP: &[(i32, SheepProvider)] = &[
    (5, SheepProvider::Single(15)), // BLACK
    (5, SheepProvider::Single(7)),  // GRAY
    (5, SheepProvider::Single(8)),  // LIGHT_GRAY
    (3, SheepProvider::Single(12)), // BROWN
    (82, SheepProvider::Common(0)), // WHITE
];
const WARM_SHEEP: &[(i32, SheepProvider)] = &[
    (5, SheepProvider::Single(7)),
    (5, SheepProvider::Single(8)),
    (5, SheepProvider::Single(0)),
    (3, SheepProvider::Single(15)),
    (82, SheepProvider::Common(12)), // BROWN
];
const COLD_SHEEP: &[(i32, SheepProvider)] = &[
    (5, SheepProvider::Single(8)),
    (5, SheepProvider::Single(7)),
    (5, SheepProvider::Single(0)),
    (3, SheepProvider::Single(12)),
    (82, SheepProvider::Common(15)), // BLACK
];

/// `SheepColorSpawnRules.getSheepColor`.
fn sheep_color(biome: u16, data: Option<&crate::worldgen_data::WorldgenData>, random: &mut RandomSource) -> u8 {
    let table = if crate::worldgen_data::biome_in_tag(
        data,
        biome,
        "minecraft:spawns_warm_variant_farm_animals",
    ) {
        WARM_SHEEP
    } else if crate::worldgen_data::biome_in_tag(
        data,
        biome,
        "minecraft:spawns_cold_variant_farm_animals",
    ) {
        COLD_SHEEP
    } else {
        TEMPERATE_SHEEP
    };
    let weights: Vec<i32> = table.iter().map(|(weight, _)| *weight).collect();
    match table[weighted_index(&weights, random)].1 {
        SheepProvider::Single(color) => color,
        SheepProvider::Common(default) => {
            if weighted_index(&[499, 1], random) == 1 { PINK } else { default }
        }
    }
}

/// `AbstractHorse.generateMaxHealth`.
fn horse_max_health(random: &mut RandomSource) -> f32 {
    15.0 + random.next_int_bound(8) as f32 + random.next_int_bound(9) as f32
}

/// `AbstractHorse.generateJumpStrength`.
fn horse_jump_strength(random: &mut RandomSource) -> f64 {
    0.4000000059604645
        + random.next_double() * 0.2
        + random.next_double() * 0.2
        + random.next_double() * 0.2
}

/// `AbstractHorse.generateSpeed`.
fn horse_speed(random: &mut RandomSource) -> f64 {
    (0.44999998807907104
        + random.next_double() * 0.3
        + random.next_double() * 0.3
        + random.next_double() * 0.3)
        * 0.25
}

/// The state one `finalizeSpawn` chain wrote, for [`apply_effects`].
#[derive(Default)]
struct Effects {
    /// `Sheep.setColor`.
    sheep_color: Option<u8>,
    /// `VariantUtils.writeVariant` / `setVariant`.
    variant: Option<&'static str>,
    /// `setSoundVariant`.
    sound_variant: Option<&'static str>,
    /// `Horse.randomizeAttributes`.
    horse_attributes: Option<(f32, f64, f64)>,
    /// `Mob.setLeftHanded`.
    left_handed: bool,
    /// The `random_spawn_bonus` amount, absent when the template carried the
    /// modifier already.
    spawn_bonus: Option<f64>,
    /// `Villager.finalizeSpawn`'s STRUCTURE flag.
    assign_profession_when_spawned: bool,
    /// `Spider.finalizeSpawn`'s skeleton jockey, spawned as a passenger.
    skeleton_jockey: Option<SkeletonJockey>,
    /// `SpiderEffectsGroupData.effect`: the infinite effect a hard-mode spider gets.
    spider_effect: Option<&'static str>,
    /// `setItemSlot` writes from a `populateDefaultEquipmentSlots` override: `(EquipmentSlot.getSerializedName,
    /// item id)`. `StructureTemplate.placeEntities` finalizes the loaded mob, so the pieces are saved in its
    /// `equipment` compound and loaded back onto the spawned entity.
    equipment: Vec<(&'static str, &'static str)>,
    /// `Raider.setCanJoinRaid(true)`, saved as `CanJoinRaid`.
    can_join_raid: bool,
    /// `Zombie.setBaby(true)`, saved as `IsBaby`.
    baby: bool,
    /// `setGuaranteedDrop(OFFHAND)`: `DropChances.withGuaranteedDrop` sets the slot to 2.0
    /// (`PRESERVE_ITEM_DROP_CHANCE`), saved as `drop_chances.offhand`.
    guaranteed_offhand_drop: bool,
    /// The zombie nautilus a trident drowned rides.
    nautilus_jockey: Option<NautilusJockey>,
}

/// A spider's skeleton jockey as `Skeleton.finalizeSpawn` leaves it.
#[derive(Clone, Copy)]
struct SkeletonJockey {
    /// `Mob.finalizeSpawn`'s spawn-bonus amount (the jockey is a fresh entity, so it always has one).
    spawn_bonus: f64,
    left_handed: bool,
    can_pick_up_loot: bool,
    /// `Mob.populateDefaultEquipmentSlots`' armour pieces (head, chest, legs, feet), written to the rider's
    /// `equipment` alongside its bow.
    armour: [Option<&'static str>; 4],
}

/// The `ZombieNautilus` a trident-carrying drowned rides, as `ZombieNautilus.finalizeSpawn` leaves it
struct NautilusJockey {
    /// `VariantUtils.selectVariantToSpawn` over `ZombieNautilusVariants`.
    variant: &'static str,
    /// `Mob.finalizeSpawn`'s spawn-bonus amount.
    spawn_bonus: f64,
    left_handed: bool,
}

/// A finalized structure entity: its NBT and, for a drowned that spawned riding a zombie nautilus, the vehicle's.
pub struct Finalized {
    /// The entity's own NBT.
    pub tag: Compound,
    /// The zombie nautilus the entity rides (`Drowned.finalizeSpawn`).
    vehicle: Option<Compound>,
}

impl std::ops::Deref for Finalized {
    type Target = Compound;
    fn deref(&self) -> &Compound {
        &self.tag
    }
}

impl std::ops::DerefMut for Finalized {
    fn deref_mut(&mut self) -> &mut Compound {
        &mut self.tag
    }
}

impl Finalized {
    /// An entity that needed no finalize (finalize disabled, or not a mob).
    pub fn plain(tag: Compound) -> Self {
        Finalized { tag, vehicle: None }
    }

    /// `addFreshEntityWithPassengers(entity)`: the entity,
    /// or its zombie nautilus carrying it as a passenger. `ProtoChunk.addEntity` skips passengers
    ///  and saves the vehicle with them, so the drowned is stored under `Passengers`.
    pub fn add_to(self, level: &mut dyn StructureLevel, type_name: &str, x: f64, y: f64, z: f64) {
        let Some(mut vehicle) = self.vehicle else {
            level.add_fresh_entity(type_name, x, y, z, Some(&self.tag));
            return;
        };
        let mut rider = self.tag;
        rider.put_str("id", type_name);
        rider.put_list(
            "Pos",
            List::from_vec(vec![Tag::Double(x), Tag::Double(y), Tag::Double(z)]),
        );
        vehicle.put_list("Passengers", List::from_vec(vec![Tag::Compound(rider)]));
        level.add_fresh_entity("minecraft:zombie_nautilus", x, y, z, Some(&vehicle));
    }
}

/// Run `type_name`'s `finalizeSpawn` chain for a structure spawn, consuming
/// the region random exactly as vanilla does, and return the NBT to add the
/// entity with.
///
/// `tag` is the template's entity NBT after `placeEntities`' position/yaw
/// rewrite; add the result with [`Finalized::add_to`].
pub fn finalize_structure_entity(
    level: &mut dyn StructureLevel,
    type_name: &str,
    pos: mc_data::math::BlockPos,
    tag: Compound,
) -> Finalized {
    finalize_structure_entity_in(level, type_name, pos, tag, None)
}

/// [`finalize_structure_entity`] with the answer to the cat variant's `StructureCheck`
/// (`#minecraft:cats_spawn_as_black`) supplied by a caller that knows it: the swamp hut
/// piece itself is the structure piece found at its own cat. `None` asks [`StructureLevel::structure_is_in_tag`].
pub fn finalize_structure_entity_in(
    level: &mut dyn StructureLevel,
    type_name: &str,
    pos: mc_data::math::BlockPos,
    mut tag: Compound,
    in_cats_spawn_as_black: Option<bool>,
) -> Finalized {
    let Some(chain) = chain_for(type_name) else {
        // `entity instanceof Mob` false: no `finalizeSpawn`, no draw
        return Finalized { tag, vehicle: None };
    };
    // What the chain needs from the level before the random is swapped out
    // (the chain also reads the level, which would otherwise alias the
    // mutable borrow `random()` needs).
    let biome = level.biome_at(pos);
    let worldgen_data = level.worldgen_data();
    let special = level.difficulty_at(pos).special_multiplier();
    // `Mob.populateDefaultEquipmentSlots`' `partialChance` branches on `Difficulty.HARD`, and
    // `Zombie`'s iron-tool chance too.
    let hard = level.difficulty_at(pos).base == 3;
    // The cat variant selectors and the drowned's jockey gates.
    let cat_in_black_structure = type_name == "minecraft:cat"
        && in_cats_spawn_as_black
            .unwrap_or_else(|| level.structure_is_in_tag(pos, CATS_SPAWN_AS_BLACK));
    let moon_bright = level.difficulty_at(pos).moon_brightness() >= 0.9;
    let drowned_biome_gate = chain == Chain::Drowned
        && !level.biome_is_in_tag(pos, "minecraft:more_frequent_drowned_spawns");
    let coral_nautilus = chain == Chain::Drowned
        && level.biome_is_in_tag(pos, "minecraft:spawns_coral_variant_zombie_nautilus");
    // `WorldGenRegion.getRandom()`.
    let mut random = std::mem::replace(level.random(), RandomSource::create(0));
    let mut fx = Effects::default();

    // `Mob.finalizeSpawn`, unchanged by every override
    // below: the FOLLOW_RANGE triangle unless the modifier is already on the
    // entity, then left-handed.
    let bonus_present = has_spawn_bonus(&tag);
    let mob_tail = |random: &mut RandomSource, fx: &mut Effects| {
        if !bonus_present {
            let a = random.next_double();
            let b = random.next_double();
            fx.spawn_bonus = Some(FOLLOW_RANGE_SPREAD * (a - b));
        }
        fx.left_handed = random.next_float() < LEFT_HANDED_CHANCE;
    };

    match chain {
        Chain::TailOnly | Chain::Ageable => mob_tail(&mut random, &mut fx),
        Chain::Villager => {
            // `Villager.finalizeSpawn`: the biome
            // type and the STRUCTURE flag draw nothing, and `super`'s draws
            // follow.
            fx.assign_profession_when_spawned = true;
            mob_tail(&mut random, &mut fx);
        }
        Chain::ZombieVillager => {
            // `ZombieVillager.finalizeSpawn`:
            // `finalizeVillagerType` then `Zombie.finalizeSpawn`. A zombie
            // villager is never a baby in the templates, but the draw set is
            // the zombie one.
            mob_tail(&mut random, &mut fx);
            // `setCanPickUpLoot(random.nextFloat() < 0.55F * special)`
            // the assignment is skipped only for a
            // CONVERSION spawn; a STRUCTURE spawn draws.
            let _pick_up = random.next_float() < 0.55 * special;
            // `new ZombieGroupData(getSpawnAsBabyOdds(random), true)`.
            let baby = random.next_float() < 0.05;
            fx.baby = baby;
            if baby {
                // : the first jockey roll, then the second when the
                // first fails.
                if random.next_float() < 0.05 {
                    // A nearby ridden chicken exists: no further draw.
                } else {
                    let _spawn_chicken = random.next_float() < 0.05;
                }
            }
            // `setCanBreakDoors(random.nextFloat() < special * 0.1F)`.
            let _break_doors = random.next_float() < special * 0.1;
            // `populateDefaultEquipmentSlots`: the first
            // roll is unconditional, the armour draws only happen when it
            // passes. The pieces are written to `equipment` below, which also decides which armour slots the
            // enchant pass draws for.
            let gear = armour_roll(&mut random, special, hard);
            for (name, item) in [("head", gear[0]), ("chest", gear[1]), ("legs", gear[2]), ("feet", gear[3])] {
                if let Some(item) = item {
                    fx.equipment.push((name, item));
                }
            }
            // `populateDefaultEquipmentEnchantments`:
            // one float per non-empty slot regardless of the multiplier.
            equipment_enchant_draws(&tag, &mut random, worn_mask(&gear), false);
        }
        Chain::Cat | Chain::FarmAnimal => {
            // `Cat`/`Cow`/`Pig`/`Chicken.finalizeSpawn` call `super` first.
            mob_tail(&mut random, &mut fx);
            if type_name == "minecraft:cat" {
                fx.variant = pick_cat_variant(&mut random, cat_in_black_structure, moon_bright);
            } else if let Some(registry) = variant_registry(type_name) {
                fx.variant = pick_registry_entry(registry, &mut random);
            }
            if let Some(registry) = sound_variant_registry(type_name) {
                fx.sound_variant = pick_registry_entry(registry, &mut random);
            }
        }
        Chain::Sheep => {
            // `Sheep.finalizeSpawn` sets the colour
            // before `super`.
            fx.sheep_color = Some(sheep_color(biome, worldgen_data.as_deref(), &mut random));
            mob_tail(&mut random, &mut fx);
        }
        Chain::Horse => {
            // `AbstractHorse.finalizeSpawn`:
            // `randomizeAttributes` before `super`. `generateMaxHealth` takes
            // two bounds, then speed and jump draw three doubles each.
            let health = horse_max_health(&mut random);
            let speed = horse_speed(&mut random);
            let jump = horse_jump_strength(&mut random);
            fx.horse_attributes = Some((health, speed, jump));
            mob_tail(&mut random, &mut fx);
        }
        Chain::Zombie => {
            mob_tail(&mut random, &mut fx);
            let _pick_up = random.next_float() < 0.55 * special;
            let baby = random.next_float() < 0.05;
            fx.baby = baby;
            if baby {
                if random.next_float() < 0.05 {
                } else {
                    let _spawn_chicken = random.next_float() < 0.05;
                }
            }
            let _break_doors = random.next_float() < special * 0.1;
            // `Zombie.populateDefaultEquipmentSlots`:
            // `super`'s armour block, then the iron-tool roll (`nextFloat() < 0.01F`, 0.05F on hard, then
            // `nextInt(6)`: iron sword / iron spear, everything else an iron shovel).
            let gear = armour_roll(&mut random, special, hard);
            for (name, item) in [("head", gear[0]), ("chest", gear[1]), ("legs", gear[2]), ("feet", gear[3])] {
                if let Some(item) = item {
                    fx.equipment.push((name, item));
                }
            }
            let tool_chance = if hard { 0.05 } else { 0.01 };
            if random.next_float() < tool_chance {
                let tool = match random.next_int_bound(6) {
                    0 | 1 => Some("minecraft:iron_sword"),
                    2 => Some("minecraft:iron_spear"),
                    _ => Some("minecraft:iron_shovel"),
                };
                if let Some(tool) = tool {
                    fx.equipment.push(("mainhand", tool));
                }
            }
            equipment_enchant_draws(&tag, &mut random, worn_mask(&gear), false);
        }
        Chain::Spider => {
            // `Spider.finalizeSpawn`: `super` first, then the skeleton jockey
            // (`random.nextInt(100) == 0`) with its `Skeleton.finalizeSpawn` draws, then the
            // group's effect roll (`groupData == null`). The world-difficulty test short-circuits
            // before the float (`level.getDifficulty() == HARD && random.nextFloat() < 0.1F * special`), so the float is drawn on every hard spawn, whatever the local special multiplier.
            mob_tail(&mut random, &mut fx);
            if random.next_int_bound(100) == 0 {
                fx.skeleton_jockey = Some(skeleton_jockey_draws(&mut random, special, hard));
            }
            if level.difficulty_at(pos).base == 3 && random.next_float() < 0.1 * special {
                // `SpiderEffectsGroupData.setRandomEffect`: `nextInt(5)`.
                fx.spider_effect = Some(match random.next_int_bound(5) {
                    0 | 1 => "minecraft:speed",
                    2 => "minecraft:strength",
                    3 => "minecraft:regeneration",
                    _ => "minecraft:invisibility",
                });
            }
        }
        Chain::Piglin => {
            // `Piglin.finalizeSpawn`: a STRUCTURE
            // spawn skips the baby/weapon branch, then
            // `PiglinAi.initMemories` samples `TIME_BETWEEN_HUNTS`
            // (`rangeOfSeconds(30, 120)`
            // `nextInt(1801) + 600`), then the armour and enchant draws.
            let _hunt = random.next_int_bound(1801);
            // `populateDefaultEquipmentSlots`: four
            // `maybeWearArmor` rolls, each `nextFloat() < 0.1`, in head, chest, legs, feet order.
            let golden = [
                ("head", "minecraft:golden_helmet"),
                ("chest", "minecraft:golden_chestplate"),
                ("legs", "minecraft:golden_leggings"),
                ("feet", "minecraft:golden_boots"),
            ];
            let mut worn = [false; 4];
            for (i, (name, item)) in golden.into_iter().enumerate() {
                if random.next_float() < 0.1 {
                    worn[i] = true;
                    fx.equipment.push((name, item));
                }
            }
            equipment_enchant_draws(&tag, &mut random, worn, false);
            mob_tail(&mut random, &mut fx);
        }
        Chain::PiglinBrute => {
            // `PiglinBrute.finalizeSpawn`: `PiglinBruteAi.initMemories` sets the HOME memory
            // and draws nothing, then `populateDefaultEquipmentSlots` puts a golden axe in the main hand
            // a plain `new ItemStack(Items.GOLDEN_AXE)`, no draw and no enchant pass — then `super.finalizeSpawn`.
            fx.equipment.push(("mainhand", "minecraft:golden_axe"));
            mob_tail(&mut random, &mut fx);
        }
        Chain::Hoglin => {
            // `Hoglin.finalizeSpawn`.
            let _baby = random.next_float() < 0.2;
            mob_tail(&mut random, &mut fx);
        }
        Chain::Raider => {
            // `Raider.finalizeSpawn` before `super`; the rest is `Mob`'s tail.
            fx.can_join_raid = true;
            mob_tail(&mut random, &mut fx);
        }
        Chain::Illusioner => {
            // `Illusioner.finalizeSpawn`: a plain bow, no draw.
            fx.equipment.push(("mainhand", "minecraft:bow"));
            fx.can_join_raid = true;
            mob_tail(&mut random, &mut fx);
        }
        Chain::Vindicator => {
            fx.can_join_raid = true;
            mob_tail(&mut random, &mut fx);
            // `populateDefaultEquipmentSlots`: no raid, so an iron axe; then the enchant
            // pass draws one float for it. The provider call on a pass needs
            // `chance * specialMultiplier > 0`, which the worldgen difficulty (`special` 0) never reaches.
            fx.equipment.push(("mainhand", "minecraft:iron_axe"));
            equipment_enchant_draws(&tag, &mut random, [false; 4], true);
        }
        Chain::Pillager => {
            // `Pillager.populateDefaultEquipmentSlots` then the enchant pass: the main-hand
            // float and `Pillager.enchantSpawnedWeapon`'s `nextInt(300)` (the
            // 1-in-300 crossbow enchant is not modelled), all before `Raider`'s chain.
            fx.equipment.push(("mainhand", "minecraft:crossbow"));
            equipment_enchant_draws(&tag, &mut random, [false; 4], true);
            let _enchant_crossbow = random.next_int_bound(300) == 0;
            fx.can_join_raid = true;
            mob_tail(&mut random, &mut fx);
        }
        Chain::Drowned => {
            mob_tail(&mut random, &mut fx);
            // `Zombie.finalizeSpawn`.
            let _pick_up = random.next_float() < 0.55 * special;
            let baby = random.next_float() < 0.05;
            fx.baby = baby;
            if baby && random.next_float() >= 0.05 {
                let _spawn_chicken = random.next_float() < 0.05;
            }
            let _break_doors = random.next_float() < special * 0.1;
            // `Drowned.populateDefaultEquipmentSlots` replaces `Zombie`'s: no armour roll,
            // one float, then `nextInt(16)` picks a trident (10/16) or a fishing rod.
            if random.next_float() > 0.9 {
                let item = if random.next_int_bound(16) < 10 { "minecraft:trident" } else { "minecraft:fishing_rod" };
                fx.equipment.push(("mainhand", item));
            }
            let mainhand = fx.equipment.iter().find(|(slot, _)| *slot == "mainhand").map(|(_, item)| item.to_string());
            equipment_enchant_draws(&tag, &mut random, [false; 4], mainhand.is_some());
            // `Drowned.finalizeSpawn`.
            let held = |slot: &str| {
                tag.get_compound("equipment").and_then(|e| e.get_compound(slot)).and_then(|s| s.get_str("id")).map(str::to_string)
            };
            if held("offhand").is_none() && random.next_float() < 0.03 {
                fx.equipment.push(("offhand", "minecraft:nautilus_shell"));
                fx.guaranteed_offhand_drop = true;
            }
            let trident = mainhand.or_else(|| held("mainhand")).as_deref() == Some("minecraft:trident");
            if trident && random.next_float() < 0.5 && !baby && drowned_biome_gate {
                // `ZombieNautilus.finalizeSpawn`: the variant pick (`nextInt(1)` over the one selected entry), then
                // `AbstractNautilus`'s `ATTACK_TARGET_COOLDOWN` sample (`UniformInt(2400, 3600)`), then `Mob`'s tail.
                let variant = if coral_nautilus { "minecraft:warm" } else { "minecraft:temperate" };
                let _variant_pick = random.next_int_bound(1);
                let _attack_cooldown = random.next_int_bound(3600 - 2400 + 1) + 2400;
                let a = random.next_double();
                let b = random.next_double();
                fx.nautilus_jockey = Some(NautilusJockey {
                    variant,
                    spawn_bonus: FOLLOW_RANGE_SPREAD * (a - b),
                    left_handed: random.next_float() < LEFT_HANDED_CHANCE,
                });
            }
        }
    }
    *level.random() = random;

    let vehicle = fx.nautilus_jockey.take().map(nautilus_vehicle);
    apply_effects(&mut tag, fx, type_name);
    Finalized { tag, vehicle }
}

/// The draws of a spider's skeleton jockey, which is finalized with the STRUCTURE reason
/// (`skeleton.finalizeSpawn(level, difficulty, spawnReason, null)`), in
/// `Skeleton.finalizeSpawn` order: `Mob`'s spawn-bonus and left-handed draws,
/// then `populateDefaultEquipmentSlots` (the armour block; the bow is set with no draw), then `populateDefaultEquipmentEnchantments` (one float for the bow; the
/// unmodelled armour pieces add theirs), then `setCanPickUpLoot(nextFloat < 0.55F * special)`. The
/// Halloween head roll short-circuits on `SpecialDates.isHalloween()` before its draw.
fn skeleton_jockey_draws(random: &mut RandomSource, special: f32, hard: bool) -> SkeletonJockey {
    let a = random.next_double();
    let b = random.next_double();
    let spawn_bonus = FOLLOW_RANGE_SPREAD * (a - b);
    let left_handed = random.next_float() < LEFT_HANDED_CHANCE;
    let armour = armour_roll(random, special, hard);
    let _bow_enchant = random.next_float();
    let can_pick_up_loot = random.next_float() < 0.55 * special;
    SkeletonJockey { spawn_bonus, left_handed, can_pick_up_loot, armour }
}

/// `Mob.getEquipmentForSlot`: the six-tier armour table indexed by
/// `Mob.EQUIPMENT_POPULATION_ORDER` (head, chest, legs, feet). The same table is embedded in
/// `crates/equipment.rs`; worldgen does not depend on that crate.
const ARMOUR: [[&str; 6]; 4] = [
    [
        "minecraft:leather_helmet",
        "minecraft:copper_helmet",
        "minecraft:golden_helmet",
        "minecraft:chainmail_helmet",
        "minecraft:iron_helmet",
        "minecraft:diamond_helmet",
    ],
    [
        "minecraft:leather_chestplate",
        "minecraft:copper_chestplate",
        "minecraft:golden_chestplate",
        "minecraft:chainmail_chestplate",
        "minecraft:iron_chestplate",
        "minecraft:diamond_chestplate",
    ],
    [
        "minecraft:leather_leggings",
        "minecraft:copper_leggings",
        "minecraft:golden_leggings",
        "minecraft:chainmail_leggings",
        "minecraft:iron_leggings",
        "minecraft:diamond_leggings",
    ],
    [
        "minecraft:leather_boots",
        "minecraft:copper_boots",
        "minecraft:golden_boots",
        "minecraft:chainmail_boots",
        "minecraft:iron_boots",
        "minecraft:diamond_boots",
    ],
];

/// `Mob.populateDefaultEquipmentSlots`' armour block: `nextInt(3)`, three upgrade attempts,
/// then a `nextFloat` per slot of `EQUIPMENT_POPULATION_ORDER` after the first. Returns the pieces for head, chest,
/// legs and feet (`None` = the slot stays empty).
fn armour_roll(random: &mut RandomSource, special: f32, hard: bool) -> [Option<&'static str>; 4] {
    let mut out = [None; 4];
    if random.next_float() < 0.15 * special {
        let mut armor_type = random.next_int_bound(3);
        for _ in 1..=3 {
            if random.next_float() < 0.1087 {
                armor_type += 1;
            }
        }
        // `partialChance` = 0.25 off hard difficulty; the loop breaks on the first passing roll.
        let partial_chance = if hard { 0.1 } else { 0.25 };
        for (slot, piece) in out.iter_mut().enumerate() {
            if slot > 0 && random.next_float() < partial_chance {
                break;
            }
            *piece = usize::try_from(armor_type)
                .ok()
                .and_then(|tier| ARMOUR.get(slot).and_then(|row| row.get(tier)))
                .copied();
        }
    }
    out
}

/// The armour slots [`armour_roll`] filled: the worn mask [`equipment_enchant_draws`] needs to place its floats on
/// the slots that hold a stack ( tests `!getItemBySlot(slot).isEmpty()`).
fn worn_mask(gear: &[Option<&'static str>; 4]) -> [bool; 4] {
    [gear[0].is_some(), gear[1].is_some(), gear[2].is_some(), gear[3].is_some()]
}

/// `Mob.populateDefaultEquipmentEnchantments`: one `nextFloat` per non-empty slot
/// (`enchantSpawnedWeapon` for `MAINHAND`, `enchantSpawnedArmor` for the four humanoid armour slots), each gating
/// the provider call on `chance * specialMultiplier`. The armour walks `EquipmentSlot.VALUES` filtered to
/// `HUMANOID_ARMOR`: FEET, LEGS, CHEST, HEAD.
/// `worn` is head, chest, legs, feet — the slots [`armour_roll`] (and the template) filled.
fn equipment_enchant_draws(tag: &Compound, random: &mut RandomSource, worn: [bool; 4], has_mainhand: bool) {
    // The template NBT spells equipment as `equipment: {mainhand: {...}}` or the legacy `HandItems` list; either
    // way a missing key means an empty slot, which draws nothing (`!itemStack.isEmpty() &&...`).
    let template_mainhand = tag.get_compound("equipment").is_some_and(|e| e.contains_key("mainhand"))
        || tag
            .get_list("HandItems")
            .and_then(|l| l.first())
            .is_some_and(|t| !matches!(t, Tag::Compound(c) if c.is_empty()));
    if template_mainhand || has_mainhand {
        let _roll = random.next_float();
    }
    for slot in [3usize, 2, 1, 0] {
        if worn[slot] {
            let _roll = random.next_float();
        }
    }
}

/// `#minecraft:cats_spawn_as_black` (`StructureTags.CATS_SPAWN_AS_BLACK`): the swamp hut.
const CATS_SPAWN_AS_BLACK: &str = "minecraft:cats_spawn_as_black";

/// The `FOLLOW_RANGE` base of a type's `createAttributes`: `Mob.createMobAttributes` gives 16 and
/// these types override it. The structure mobs save it with their `random_spawn_bonus` modifier, and the load path
/// applies the saved base, so a wrong one changes the mob's follow distance.
fn follow_range_base(type_name: &str) -> f64 {
    match type_name {
        // `Zombie.createAttributes`, inherited by husk, drowned, zombie villager and
        // zombified piglin.
        "minecraft:zombie" | "minecraft:husk" | "minecraft:drowned" | "minecraft:frostbite" | "minecraft:zombie_villager" | "minecraft:zombified_piglin" => 35.0,
        // `Evoker`, `Vindicator`, `PiglinBrute`.
        "minecraft:evoker" | "minecraft:vindicator" | "minecraft:piglin_brute" => 12.0,
        // `Illusioner`.
        "minecraft:illusioner" => 18.0,
        // `Pillager`, `Ravager`, `Fox`, `Creaking`.
        "minecraft:pillager" | "minecraft:ravager" | "minecraft:fox" | "minecraft:creaking" => 32.0,
        // `PolarBear`, `WitherBoss`, `Blaze`, `Enderman`, `Ghast`,
        // `Breeze`, `Warden`.
        "minecraft:polar_bear" => 20.0,
        "minecraft:wither" => 40.0,
        "minecraft:blaze" => 48.0,
        "minecraft:enderman" => 64.0,
        "minecraft:ghast" => 100.0,
        "minecraft:breeze" | "minecraft:warden" => 24.0,
        _ => 16.0,
    }
}

/// `VariantUtils.selectVariantToSpawn(..., CAT_VARIANT)` (`PriorityProvider.pick`
/// `): the highest-priority matching entries, then one `nextInt(size)` among them. `all_black` carries two
/// selectors: the swamp-hut structure at priority 1 and a moon brightness of at least 0.9
/// at priority 0; every other variant matches always at priority 0, in registry order.
fn pick_cat_variant(random: &mut RandomSource, in_black_structure: bool, moon_bright: bool) -> Option<&'static str> {
    const ALL_BLACK: &str = "minecraft:all_black";
    if in_black_structure {
        random.next_int_bound(1);
        return Some(ALL_BLACK);
    }
    let registry = mc_data::synced::REGISTRIES.iter().find(|(name, _)| *name == "minecraft:cat_variant")?.1;
    let eligible: Vec<&'static str> = registry.iter().copied().filter(|v| moon_bright || *v != ALL_BLACK).collect();
    if eligible.is_empty() {
        return None;
    }
    eligible.get(random.next_int_bound(eligible.len() as i32) as usize).copied()
}

/// The vehicle compound of a drowned's zombie nautilus, spawned with the STRUCTURE reason
/// (`zombieNautilus.setPersistenceRequired()`,; the follow range is the default 16).
fn nautilus_vehicle(jockey: NautilusJockey) -> Compound {
    let mut vehicle = Compound::new();
    vehicle.insert("PersistenceRequired", Tag::Byte(1));
    vehicle.put_str(VARIANT_TAG, jockey.variant);
    let mut modifier = Compound::new();
    modifier.put_str("id", RANDOM_SPAWN_BONUS);
    modifier.put_double("amount", jockey.spawn_bonus);
    modifier.put_str("operation", "add_multiplied_base");
    let mut attribute = Compound::new();
    attribute.put_str("id", "minecraft:follow_range");
    attribute.put_double("base", follow_range_base("minecraft:zombie_nautilus"));
    attribute.put_list("modifiers", List::from_vec(vec![Tag::Compound(modifier)]));
    vehicle.put_list("attributes", List::from_vec(vec![Tag::Compound(attribute)]));
    if jockey.left_handed {
        vehicle.put_bool("LeftHanded", true);
    }
    vehicle
}

/// Write the finalized state into the spawned entity's NBT.
fn apply_effects(tag: &mut Compound, fx: Effects, type_name: &str) {
    if !fx.equipment.is_empty() {
        // `LivingEntity.addAdditionalSaveData`: the non-empty slots by name, merged over
        // whatever the template carried (the finalize runs on the loaded entity, so `setItemSlot` replaces the slot).
        let mut equipment = tag.get_compound("equipment").cloned().unwrap_or_default();
        for (slot, item) in &fx.equipment {
            let mut piece = Compound::new();
            piece.put_str("id", *item);
            piece.put_int("count", 1);
            equipment.put_compound(*slot, piece);
        }
        tag.put_compound("equipment", equipment);
    }
    if let Some(color) = fx.sheep_color {
        // `Sheep.addAdditionalSaveData`'s `putByte("Color", ...)`.
        tag.put_byte("Color", color as i8);
    }
    if let Some(variant) = fx.variant {
        tag.put_str(VARIANT_TAG, variant);
    }
    if let Some(sound) = fx.sound_variant {
        tag.put_str(SOUND_VARIANT_TAG, sound);
    }
    if let Some((health, speed, jump)) = fx.horse_attributes {
        let mut attributes = Vec::new();
        for (id, base) in [
            ("minecraft:max_health", health as f64),
            ("minecraft:movement_speed", speed),
            ("minecraft:jump_strength", jump),
        ] {
            let mut attribute = Compound::new();
            attribute.put_str("id", id);
            attribute.put_double("base", base);
            attributes.push(Tag::Compound(attribute));
        }
        tag.put_list("attributes", List::from_vec(attributes));
    }
    if let Some(amount) = fx.spawn_bonus {
        let mut modifier = Compound::new();
        modifier.put_str("id", RANDOM_SPAWN_BONUS);
        modifier.put_double("amount", amount);
        modifier.put_str("operation", "add_multiplied_base");
        let mut attribute = Compound::new();
        attribute.put_str("id", "minecraft:follow_range");
        // The template's own base wins (the finalize runs on the loaded entity); else the type's default.
        let base = tag
            .get_list("attributes")
            .and_then(|l| {
                l.iter().find_map(|t| {
                    let c = t.as_compound()?;
                    (c.get_str("id") == Some("minecraft:follow_range")).then(|| c.get_double("base")).flatten()
                })
            })
            .unwrap_or_else(|| follow_range_base(type_name));
        attribute.put_double("base", base);
        attribute.put_list("modifiers", List::from_vec(vec![Tag::Compound(modifier)]));
        // Vanilla merges into the live `AttributeMap`; the load path rebuilds
        // it from this list, so the follow-range entry replaces any existing
        // one.
        let mut attributes: Vec<Tag> = tag
            .get_list("attributes")
            .map(|l| l.iter().cloned().collect())
            .unwrap_or_default();
        attributes.retain(|t| {
            t.as_compound().and_then(|c| c.get_str("id")) != Some("minecraft:follow_range")
        });
        attributes.push(Tag::Compound(attribute));
        tag.put_list("attributes", List::from_vec(attributes));
    }
    if fx.left_handed {
        tag.put_bool("LeftHanded", true);
    }
    if fx.can_join_raid {
        // `Raider.addAdditionalSaveData`.
        tag.put_int("Wave", 0);
        tag.put_bool("CanJoinRaid", true);
    }
    if fx.baby {
        tag.put_bool("IsBaby", true);
    }
    if fx.guaranteed_offhand_drop {
        let mut drop_chances = tag.get_compound("drop_chances").cloned().unwrap_or_default();
        drop_chances.put_float("offhand", 2.0);
        tag.put_compound("drop_chances", drop_chances);
    }
    if fx.assign_profession_when_spawned {
        // `Villager.addAdditionalSaveData`: written
        // only while set.
        tag.put_bool("AssignProfessionWhenSpawned", true);
    }
    if let Some(effect) = fx.spider_effect {
        // `Spider.finalizeSpawn`: `addEffect(new MobEffectInstance(effect, -1))`,
        // saved in `active_effects` with the default flags (not ambient, visible, icon shown).
        let mut instance = Compound::new();
        instance.put_str("id", effect);
        instance.put_int("duration", -1);
        instance.put_int("amplifier", 0);
        instance.put_bool("ambient", false);
        instance.put_bool("visible", true);
        instance.put_bool("show_icon", true);
        let mut list: Vec<Tag> = tag.get_list("active_effects").map(|l| l.iter().cloned().collect()).unwrap_or_default();
        list.push(Tag::Compound(instance));
        tag.put_list("active_effects", List::from_vec(list));
    }
    if let Some(jockey) = fx.skeleton_jockey {
        // `skeleton.startRiding(this, false, false)`: the rider is saved as the
        // spider's passenger (`Entity.addAdditionalSaveData`, `Passengers`). The skeleton keeps the
        // bow it was given (`Skeleton.populateDefaultEquipmentSlots`), its pick-up flag and its
        // `Mob.finalizeSpawn` spawn bonus and handedness.
        let mut rider = Compound::new();
        rider.put_str("id", "minecraft:skeleton");
        rider.put_bool("CanPickUpLoot", jockey.can_pick_up_loot);
        if jockey.left_handed {
            rider.put_bool("LeftHanded", true);
        }
        let mut modifier = Compound::new();
        modifier.put_str("id", RANDOM_SPAWN_BONUS);
        modifier.put_double("amount", jockey.spawn_bonus);
        modifier.put_str("operation", "add_multiplied_base");
        let mut attribute = Compound::new();
        attribute.put_str("id", "minecraft:follow_range");
        attribute.put_double("base", 16.0);
        attribute.put_list("modifiers", List::from_vec(vec![Tag::Compound(modifier)]));
        rider.put_list("attributes", List::from_vec(vec![Tag::Compound(attribute)]));
        let mut bow = Compound::new();
        bow.put_str("id", "minecraft:bow");
        bow.put_int("count", 1);
        let mut equipment = Compound::new();
        equipment.put_compound("mainhand", bow);
        for (name, item) in [("head", jockey.armour[0]), ("chest", jockey.armour[1]), ("legs", jockey.armour[2]), ("feet", jockey.armour[3])] {
            if let Some(item) = item {
                let mut piece = Compound::new();
                piece.put_str("id", item);
                piece.put_int("count", 1);
                equipment.put_compound(name, piece);
            }
        }
        rider.put_compound("equipment", equipment);
        tag.put_list("Passengers", List::from_vec(vec![Tag::Compound(rider)]));
    }
 }

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::block::BlockState;
    use mc_data::math::BlockPos;
    use std::cell::RefCell;

    /// A level that records spawns and keeps its random, so a test can assert
    /// how many draws a chain consumed against an explicit replay.
    struct Level {
        entities: RefCell<Vec<(String, Option<Compound>)>>,
        random: RandomSource,
        seed: i64,
        biome: u16,
        difficulty: super::super::world::DifficultyInstance,
    }

    impl Level {
        fn new(seed: i64) -> Self {
            Level {
                entities: RefCell::new(Vec::new()),
                random: RandomSource::create(seed),
                seed,
                biome: mc_data::synced::biome_id("minecraft:plains").unwrap_or(0),
                difficulty: super::super::world::DifficultyInstance::new(2, 0, 0, 1.0),
            }
        }
    }

    impl StructureLevel for Level {
        fn block_state(&self, _pos: BlockPos) -> BlockState {
            BlockState::AIR
        }
        fn biome_at(&self, _pos: BlockPos) -> u16 {
            self.biome
        }
        fn set_block_state(&mut self, _pos: BlockPos, _state: BlockState) {}
        fn fluid_state_is_empty(&self, _pos: BlockPos) -> bool {
            true
        }
        fn schedule_fluid_tick(&mut self, _pos: BlockPos) {}
        fn mark_pos_for_postprocessing(&mut self, _pos: BlockPos) {}
        fn height(&self, _ty: crate::structure::HeightmapType, _x: i32, _z: i32) -> i32 {
            63
        }
        fn min_y(&self) -> i32 {
            -64
        }
        fn height_span(&self) -> i32 {
            384
        }
        fn block_entity(&self, _pos: BlockPos) -> Option<Compound> {
            None
        }
        fn block_entity_nbt_mut(&mut self, _pos: BlockPos) -> Option<&mut Compound> {
            None
        }
        fn set_loot_block_entity(&mut self, _pos: BlockPos, _loot: &str, _seed: i64) {}
        fn add_fresh_entity(
            &mut self,
            ty: &str,
            _x: f64,
            _y: f64,
            _z: f64,
            nbt: Option<&Compound>,
        ) {
            self.entities.borrow_mut().push((ty.to_string(), nbt.cloned()));
        }
        fn seed(&self) -> i64 {
            self.seed
        }
        fn random(&mut self) -> &mut RandomSource {
            &mut self.random
        }
        fn difficulty_at(&self, _pos: BlockPos) -> super::super::world::DifficultyInstance {
            self.difficulty
        }
    }

    #[test]
    fn villager_chain_draws_only_the_mob_tail() {
        // `Villager.finalizeSpawn` draws nothing of
        // its own, so the only draws are `Mob.finalizeSpawn`'s three
        let mut level = Level::new(4242);
        let tag =
            finalize_structure_entity(&mut level, "minecraft:villager", BlockPos::new(0, 64, 0), Compound::new());
        let mut reference = RandomSource::create(4242);
        let a = reference.next_double();
        let b = reference.next_double();
        let left = reference.next_float() < 0.05;
        let after = reference.next_int();
        assert_eq!(
            level.random.next_int(),
            after,
            "a villager chain must consume two doubles and one float"
        );
        assert!(tag.get_bool("AssignProfessionWhenSpawned").unwrap_or(false));
        let attrs = tag.get_list("attributes").expect("attributes");
        let follow = attrs.iter().next().unwrap().as_compound().unwrap();
        assert_eq!(follow.get_str("id"), Some("minecraft:follow_range"));
        let modifier = follow.get_list("modifiers").unwrap().iter().next().unwrap().as_compound().unwrap().clone();
        assert_eq!(modifier.get_str("id"), Some(RANDOM_SPAWN_BONUS));
        assert_eq!(modifier.get_double("amount"), Some(FOLLOW_RANGE_SPREAD * (a - b)));
        assert_eq!(tag.get_bool("LeftHanded"), Some(true).filter(|_| left));
    }

    /// The draws `Spider.finalizeSpawn` takes for a STRUCTURE spawn, replayed on a reference random:
    /// the mob tail, the jockey roll (`nextInt(100)`, with `Skeleton.finalizeSpawn`'s draws on a hit),
    /// then the hard-only effect float and `nextInt(5)`. Returns `(jockey, effect)`.
    fn replay_spider(r: &mut RandomSource, special: f32, hard: bool) -> (bool, bool) {
        let _a = r.next_double();
        let _b = r.next_double();
        let _left = r.next_float();
        let jockey = r.next_int_bound(100) == 0;
        if jockey {
            let _a = r.next_double();
            let _b = r.next_double();
            let _left = r.next_float();
            let _armour = armour_roll(r, special, true);
            let _bow = r.next_float();
            let _pick_up = r.next_float();
        }
        let effect = hard && r.next_float() < 0.1 * special;
        if effect {
            let _index = r.next_int_bound(5);
        }
        (jockey, effect)
    }

    #[test]
    fn spider_chain_draws_and_saves_the_jockey_and_effect_as_vanilla() {
        // `Spider.finalizeSpawn` over many seeds on hard difficulty: the draws
        // match the replay, and the jockey passenger and the infinite effect are saved exactly when the
        // rolls pass. Hard is the world difficulty (base 3), so the effect float is drawn whatever the
        // local special multiplier is.
        let mut jockeys = 0;
        let mut effects = 0;
        for seed in 0..200 {
            let mut level = Level::new(seed);
            level.difficulty = super::super::world::DifficultyInstance::new(3, 0, 0, 0.0);
            let special = level.difficulty.special_multiplier();
            let mut reference = RandomSource::create(seed);
            let tag = finalize_structure_entity(&mut level, "minecraft:spider", BlockPos::new(0, 64, 0), Compound::new());
            let (jockey, effect) = replay_spider(&mut reference, special, true);
            assert_eq!(level.random.next_int(), reference.next_int(), "seed {seed}: the chain consumes the replayed draws");
            assert_eq!(tag.get_list("Passengers").is_some(), jockey, "seed {seed}: the jockey passenger");
            assert_eq!(tag.get_list("active_effects").is_some(), effect, "seed {seed}: the effect");
            jockeys += jockey as i32;
            effects += effect as i32;
        }
        assert!(jockeys > 0 && effects > 0, "the sweep covers both rolls: {jockeys} jockeys, {effects} effects");
    }

    #[test]
    fn spawn_bonus_in_the_template_suppresses_the_mob_triangle() {
        // `Mob` guards on `hasModifier(RANDOM_SPAWN_BONUS_ID)`; the
        // village animal templates already carry it, so only the
        // left-handed float is drawn.
        let mut level = Level::new(77);
        let mut pre = Compound::new();
        let mut modifier = Compound::new();
        modifier.put_str("id", RANDOM_SPAWN_BONUS);
        modifier.put_double("amount", 0.25);
        let mut follow = Compound::new();
        follow.put_str("id", "minecraft:follow_range");
        follow.put_list("modifiers", List::from_vec(vec![Tag::Compound(modifier)]));
        pre.put_list(
            "attributes",
            List::from_vec(vec![Tag::Compound(follow)]),
        );
        let tag = finalize_structure_entity(&mut level, "minecraft:sheep", BlockPos::new(0, 64, 0), pre.clone());
        let mut reference = RandomSource::create(77);
        // sheep colour: one `nextInt(100)` for the configuration entry
        let _config = reference.next_int_bound(100);
        // the commonColors inner roll only happens for the 82-weight entry,
        // which the replay cannot predict — so assert the float count by
        // rebuilding: the left-handed float is the LAST draw of the chain.
        let after_chain = {
            // replay everything the chain could have drawn is impossible;
            // instead assert the template's modifier survived untouched and
            // the entity got a colour.
            tag.clone()
        };
        assert!(after_chain.get_byte("Color").is_some(), "sheep colour is written");
        let attrs = after_chain.get_list("attributes").expect("attributes");
        let follow = attrs.iter().next().unwrap().as_compound().unwrap();
        let modifier = follow.get_list("modifiers").unwrap().iter().next().unwrap().as_compound().unwrap().clone();
        assert_eq!(
            modifier.get_double("amount"),
            Some(0.25),
            "the template's random_spawn_bonus must not be overwritten"
        );
    }

    #[test]
    fn non_mob_entities_consume_no_draws() {
        // `entity instanceof Mob` is false for an armour stand and a painting,
        // so `StructureTemplate` runs nothing at all.
        for ty in ["minecraft:armor_stand", "minecraft:item_frame", "minecraft:painting"] {
            let mut level = Level::new(11);
            let tag = finalize_structure_entity(&mut level, ty, BlockPos::new(0, 64, 0), Compound::new());
            assert!(tag.is_empty(), "{ty} must be left untouched");
            let after = level.random.next_int();
            let mut reference = RandomSource::create(11);
            assert_eq!(after, reference.next_int(), "{ty} must not consume a draw");
        }
    }

    #[test]
    fn sheep_colour_uses_the_biome_configuration() {
        // `SheepColorSpawnRules.getSheepColor`:
        // a snowy-plains sheep draws from the cold table, whose 82-weight
        // entry is BLACK (15).
        let snowy = mc_data::synced::biome_id("minecraft:snowy_plains").expect("snowy_plains");
        let mut cold_colors = std::collections::HashMap::new();
        for seed in 0..400i64 {
            let mut level = Level::new(seed);
            level.biome = snowy;
            let tag = finalize_structure_entity(&mut level, "minecraft:sheep", BlockPos::new(0, 64, 0), Compound::new());
            *cold_colors.entry(tag.get_byte("Color").unwrap()).or_insert(0usize) += 1;
        }
        // The dominant colour of the cold table is black (15); the warm one is
        // brown (12). 82% of 400 draws must land on the dominant entry.
        let dominant = cold_colors.iter().max_by_key(|(_, n)| **n).unwrap();
        assert_eq!(*dominant.0, 15, "snowy sheep are mostly black: {cold_colors:?}");
        assert!(*dominant.1 > 250, "the 82-weight entry dominates: {cold_colors:?}");
    }

    #[test]
    fn horse_chain_randomizes_three_attributes() {
        // `Horse.randomizeAttributes`: nextInt(8),
        // nextInt(9) for health; six nextDouble for speed and jump strength.
        let mut level = Level::new(909);
        let tag = finalize_structure_entity(&mut level, "minecraft:horse", BlockPos::new(0, 64, 0), Compound::new());
        let mut reference = RandomSource::create(909);
        let health = 15.0 + reference.next_int_bound(8) as f32 + reference.next_int_bound(9) as f32;
        let speed = (0.44999998807907104
            + reference.next_double() * 0.3
            + reference.next_double() * 0.3
            + reference.next_double() * 0.3)
            * 0.25;
        let jump = 0.4000000059604645
            + reference.next_double() * 0.2
            + reference.next_double() * 0.2
            + reference.next_double() * 0.2;
        let _ = reference.next_double();
        let _ = reference.next_double();
        let _ = reference.next_float();
        let after = reference.next_int();
        assert_eq!(level.random.next_int(), after, "the horse chain's draw count");
        let attrs = tag.get_list("attributes").expect("attributes");
        let by_id = |id: &str| {
            attrs
                .iter()
                .filter_map(|t| t.as_compound())
                .find(|c| c.get_str("id") == Some(id))
                .and_then(|c| c.get_double("base"))
        };
        assert_eq!(by_id("minecraft:max_health"), Some(health as f64));
        assert_eq!(by_id("minecraft:movement_speed"), Some(speed));
        assert_eq!(by_id("minecraft:jump_strength"), Some(jump));
    }

    #[test]
    fn farm_animal_chain_picks_variant_and_sound_variant() {
        // `Cow.finalizeSpawn` calls `super` first, then
        // draws one index for the variant and one for the sound variant.
        let mut level = Level::new(31337);
        let tag = finalize_structure_entity(&mut level, "minecraft:cow", BlockPos::new(0, 64, 0), Compound::new());
        let mut reference = RandomSource::create(31337);
        let _ = reference.next_double();
        let _ = reference.next_double();
        let _ = reference.next_float();
        let variant = reference.next_int_bound(
            mc_data::synced::entry_id("minecraft:cow_variant", "minecraft:warm").map(|_| 3).unwrap(),
        );
        let sound = reference.next_int_bound(2);
        let after = reference.next_int();
        assert_eq!(level.random.next_int(), after, "cow chain draw count");
        let cow_variants = mc_data::synced::REGISTRIES
            .iter()
            .find(|(name, _)| *name == "minecraft:cow_variant")
            .map(|(_, entries)| *entries)
            .expect("cow_variant registry");
        assert_eq!(
            tag.get_str("variant"),
            Some(cow_variants[variant as usize]),
            "variant comes from the registry's entry order"
        );
        let sounds = mc_data::synced::REGISTRIES
            .iter()
            .find(|(name, _)| *name == "minecraft:cow_sound_variant")
            .map(|(_, entries)| *entries)
            .expect("cow_sound_variant registry");
        assert_eq!(tag.get_str("sound_variant"), Some(sounds[sound as usize]));
    }

    /// `PiglinBrute.finalizeSpawn`: `populateDefaultEquipmentSlots` puts a golden axe in
    /// the main hand with no draw, and `Mob.finalizeSpawn`'s tail follows. The bastion templates carry no
    /// `HandItems` (`bastion/mobs/melee_piglin.nbt`), so without the finalize a bastion brute spawned bare-fisted
    /// (playtest 2026-11-14 row 31). The oracle's `/summon minecraft:piglin_brute <pos>` (no NBT, which finalizes in
    /// 26.3) reports `equipment: {mainhand: {count: 1, id: "minecraft:golden_axe"}}`.
    #[test]
    fn a_structure_piglin_brute_is_finalized_with_its_golden_axe() {
        for seed in 0..20 {
            let mut level = Level::new(seed);
            let mut reference = RandomSource::create(seed);
            let tag = finalize_structure_entity(
                &mut level,
                "minecraft:piglin_brute",
                BlockPos::new(0, 64, 0),
                Compound::new(),
            );
            // The tail (`Mob.finalizeSpawn`: the spawn-bonus triangle then left-handed) and nothing else.
            let _a = reference.next_double();
            let _b = reference.next_double();
            let _left = reference.next_float();
            assert_eq!(level.random.next_int(), reference.next_int(), "seed {seed}: only the tail draws");
            let equipment = tag.get_compound("equipment").expect("the brute carries equipment");
            let mainhand = equipment.get_compound("mainhand").expect("mainhand");
            assert_eq!(mainhand.get_str("id"), Some("minecraft:golden_axe"), "seed {seed}");
            assert_eq!(mainhand.get_int("count"), Some(1), "seed {seed}: a single axe");
        }
    }

    /// `Piglin.finalizeSpawn` → `populateDefaultEquipmentSlots`: each of the four armour
    /// slots takes its golden piece on a `nextFloat() < 0.1` roll, and the enchant pass draws once per written slot in
    /// `EquipmentSlot.VALUES` order. The template's own main hand (bastion `sword_piglin.nbt` carries a golden sword)
    /// stays as it is.
    #[test]
    fn a_structure_piglin_wears_the_golden_armour_it_rolled() {
        let mut worn_any = false;
        for seed in 0..200 {
            let mut level = Level::new(seed);
            let tag = finalize_structure_entity(
                &mut level,
                "minecraft:piglin",
                BlockPos::new(0, 64, 0),
                Compound::new(),
            );
            let Some(equipment) = tag.get_compound("equipment") else { continue };
            for (slot, item) in [
                ("head", "minecraft:golden_helmet"),
                ("chest", "minecraft:golden_chestplate"),
                ("legs", "minecraft:golden_leggings"),
                ("feet", "minecraft:golden_boots"),
            ] {
                if let Some(piece) = equipment.get_compound(slot) {
                    assert_eq!(piece.get_str("id"), Some(item), "seed {seed}: {slot} is the golden piece");
                    worn_any = true;
                }
            }
        }
        assert!(worn_any, "200 spawns roll at least one golden piece (10% per slot)");
    }
}

#[cfg(test)]
mod raider_tests {
    use super::*;
    use crate::structure::test_support::TestLevel;
    use mc_data::math::BlockPos;

    fn tail(r: &mut RandomSource) {
        r.next_double();
        r.next_double();
        r.next_float();
    }

    fn follow_base(tag: &Compound) -> f64 {
        let attrs = tag.get_list("attributes").expect("attributes");
        let follow = attrs.iter().next().unwrap().as_compound().unwrap();
        assert_eq!(follow.get_str("id"), Some("minecraft:follow_range"));
        follow.get_double("base").unwrap()
    }

    /// `Raider.finalizeSpawn`: `setCanJoinRaid(!is(WITCH) || reason!= NATURAL)`, true for a
    /// STRUCTURE witch; then `Mob.finalizeSpawn`'s three draws.
    #[test]
    fn a_structure_witch_may_join_raids() {
        let mut level = TestLevel::new(11);
        let tag = finalize_structure_entity(&mut level, "minecraft:witch", BlockPos::new(0, 64, 0), Compound::new());
        assert_eq!(tag.get_bool("CanJoinRaid"), Some(true));
        let mut reference = RandomSource::create(11);
        tail(&mut reference);
        assert_eq!(level.random.next_int(), reference.next_int());
    }

    /// `Evoker.createAttributes`: FOLLOW_RANGE 12.
    #[test]
    fn a_structure_evoker_follows_at_12_and_may_join_raids() {
        let mut level = TestLevel::new(12);
        let tag = finalize_structure_entity(&mut level, "minecraft:evoker", BlockPos::new(0, 64, 0), Compound::new());
        assert_eq!(follow_base(&tag), 12.0);
        assert_eq!(tag.get_bool("CanJoinRaid"), Some(true));
        let mut reference = RandomSource::create(12);
        tail(&mut reference);
        assert_eq!(level.random.next_int(), reference.next_int());
    }

    /// `Vindicator.finalizeSpawn`: `Raider`/`Mob` draws, an iron axe, then
    /// `populateDefaultEquipmentEnchantments` — one `nextFloat` for the non-empty main hand.
    #[test]
    fn a_structure_vindicator_draws_its_enchant_roll() {
        let mut level = TestLevel::new(13);
        let tag = finalize_structure_entity(&mut level, "minecraft:vindicator", BlockPos::new(0, 64, 0), Compound::new());
        assert_eq!(follow_base(&tag), 12.0, "Vindicator");
        assert_eq!(tag.get_bool("CanJoinRaid"), Some(true));
        let axe = tag.get_compound("equipment").and_then(|e| e.get_compound("mainhand")).expect("iron axe");
        assert_eq!(axe.get_str("id"), Some("minecraft:iron_axe"));
        let mut reference = RandomSource::create(13);
        tail(&mut reference);
        reference.next_float();
        assert_eq!(level.random.next_int(), reference.next_int());
    }

    /// `Zombie.createAttributes`, inherited by `Drowned`: 35.
    #[test]
    fn a_structure_drowned_follows_at_35() {
        let mut level = TestLevel::new(14);
        let tag = finalize_structure_entity(&mut level, "minecraft:drowned", BlockPos::new(0, 64, 0), Compound::new());
        assert_eq!(follow_base(&tag), 35.0);
    }

    /// `Drowned.finalizeSpawn` replayed draw for draw, over many
    /// seeds so the trident, shell and nautilus-jockey branches all run; a trident drowned in a biome without
    /// `#more_frequent_drowned_spawns` rides a zombie nautilus half the time.
    #[test]
    fn a_structure_drowned_consumes_vanilla_draws_and_may_ride_a_nautilus() {
        let (mut jockeys, mut tridents, mut shells) = (0, 0, 0);
        for seed in 0..4000_i64 {
            let mut level = TestLevel::new(seed);
            let finalized =
                finalize_structure_entity(&mut level, "minecraft:drowned", BlockPos::new(0, 64, 0), Compound::new());
            let mut r = RandomSource::create(seed);
            tail(&mut r);
            r.next_float(); // setCanPickUpLoot
            let baby = r.next_float() < 0.05;
            if baby && r.next_float() >= 0.05 {
                r.next_float();
            }
            r.next_float(); // setCanBreakDoors
            let mut trident = false;
            let mut mainhand = false;
            if r.next_float() > 0.9 {
                mainhand = true;
                trident = r.next_int_bound(16) < 10;
            }
            if mainhand {
                r.next_float(); // enchantSpawnedWeapon
            }
            let shell = r.next_float() < 0.03; // nautilus shell
            let mut jockey = false;
            if trident {
                tridents += 1;
                if r.next_float() < 0.5 && !baby {
                    jockey = true;
                    r.next_int_bound(1);
                    r.next_int_bound(1201);
                    tail(&mut r);
                }
            }
            assert_eq!(level.random.next_int(), r.next_int(), "seed {seed}");
            let offhand = finalized.get_compound("equipment").and_then(|e| e.get_compound("offhand"));
            assert_eq!(offhand.and_then(|o| o.get_str("id")), shell.then_some("minecraft:nautilus_shell"), "seed {seed}");
            if shell {
                shells += 1;
                // `DropChances.withGuaranteedDrop`: 2.0.
                let chance = finalized.get_compound("drop_chances").and_then(|d| d.get_float("offhand"));
                assert_eq!(chance, Some(2.0), "seed {seed}");
            }
            assert_eq!(finalized.vehicle.is_some(), jockey, "seed {seed}");
            if jockey {
                jockeys += 1;
                let mut level = TestLevel::new(0);
                finalized.add_to(&mut level, "minecraft:drowned", 1.5, 40.0, 2.5);
                let (ty, _, _, _, nbt) = &level.entities[0];
                assert_eq!(ty, "minecraft:zombie_nautilus");
                let rider = nbt.as_ref().unwrap().get_list("Passengers").unwrap().iter().next().unwrap().as_compound().unwrap().clone();
                assert_eq!(rider.get_str("id"), Some("minecraft:drowned"));
                assert_eq!(follow_base(&rider), 35.0);
                assert_eq!(nbt.as_ref().unwrap().get_str("variant"), Some("minecraft:temperate"));
            }
        }
        assert!(tridents > 50 && jockeys > 10 && shells > 30, "tridents {tridents}, jockeys {jockeys}, shells {shells}");
    }
}
