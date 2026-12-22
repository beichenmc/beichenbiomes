//! Entity type registry table.

use crate::blob;

/// An entity type (registry id). Vanilla `EntityType<?>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EntityType(pub u16);

/// Generated entity-type row. All values from vanilla `EntityType` getters.
#[derive(Clone, Copy, Debug)]
pub struct EntityTypeRecord {
    /// Registry id.
    pub id: u16,
    /// Registry name, e.g. "minecraft:zombie".
    pub name: &'static str,
    /// `getDimensions().width()`.
    pub width: f32,
    /// `getDimensions().height()`.
    pub height: f32,
    /// `getDimensions().eyeHeight()`.
    pub eye_height: f32,
    /// `getCategory()` lowercase name (monster, creature, ambient, axolotls, misc, ...).
    pub category: &'static str,
    /// `clientTrackingRange()` (in chunks).
    pub client_tracking_range: u8,
    /// `updateInterval()`.
    pub update_interval: u32,
    /// `canSummon()`.
    pub can_summon: bool,
    /// `canSerialize()`.
    pub can_serialize: bool,
    /// `fireImmune()`.
    pub fire_immune: bool,
    /// `canSpawnFarFromPlayer()`.
    pub can_spawn_far_from_player: bool,
    /// `isAllowedInPeaceful()`.
    pub allowed_in_peaceful: bool,
    /// `trackDeltas()`.
    pub track_deltas: bool,
    /// `requiredFeatures().isSubsetOf(VANILLA_SET)` — false for experiment-gated types.
    pub vanilla_features: bool,
    /// `getDefaultLootTable()` id, if present.
    pub loot_table: Option<&'static str>,
}

impl EntityType {
    /// Total number of registered entity types.
    #[inline]
    pub fn count() -> usize {
        blob::store().entity_count
    }

    #[inline]
    pub fn record(self) -> &'static EntityTypeRecord {
        &blob::store().entity_tables.entities[self.0 as usize]
    }

    /// Registry name.
    #[inline]
    pub fn name(self) -> &'static str {
        self.record().name
    }

    /// Look up by registry name (exact, namespaced). Hashed: entity
    /// collision and push checks resolve every mob/boat/minecart box through
    /// this name lookup (`EntityKind::dims`), several times per entity pair per
    /// tick, and the sorted-table binary search was ~30% of a 50-player UHC
    /// tick (tick-thread profile, 2026-11-08).
    #[inline]
    pub fn from_name(name: &str) -> Option<EntityType> {
        static INDEX: std::sync::LazyLock<rustc_hash::FxHashMap<&'static str, u16>> =
            std::sync::LazyLock::new(|| blob::store().entity_tables.by_name.iter().copied().collect());
        INDEX.get(name).map(|&id| EntityType(id))
    }

    /// `getDimensions().width()`.
    #[inline]
    pub fn width(self) -> f32 {
        self.record().width
    }

    /// `getDimensions().height()`.
    #[inline]
    pub fn height(self) -> f32 {
        self.record().height
    }
}

/// `Monster` subclasses (`Monster.getFallSounds`)
/// every vanilla entity type whose class extends `Monster` (derived from the
/// 26.1.2 class tree). `Slime`/`Phantom`/`Ghast` are `Mob implements Enemy`.
pub fn is_monster(name: &str) -> bool {
    matches!(
        name.strip_prefix("minecraft:").unwrap_or(name),
        "blaze"
            | "bogged"
            | "breeze"
            | "cave_spider"
            | "creaking"
            | "creeper"
            | "drowned"
            | "elder_guardian"
            | "enderman"
            | "endermite"
            | "evoker"
            | "giant"
            | "guardian"
            | "husk"
            | "illusioner"
            | "parched"
            | "piglin"
            | "piglin_brute"
            | "pillager"
            | "ravager"
            | "silverfish"
            | "skeleton"
            | "spider"
            | "stray"
            | "vex"
            | "vindicator"
            | "warden"
            | "witch"
            | "wither"
            | "wither_skeleton"
            | "zoglin"
            | "zombie"
            | "zombie_villager"
            | "zombified_piglin"
    )
}

/// `instanceof Enemy`: every `Monster` subclass
/// ([`is_monster`]) plus the direct `Enemy` implementers `EnderDragon`,
/// `Ghast`, `Hoglin`, `MagmaCube`, `Phantom`, `Shulker` and `Slime`
pub fn is_enemy(name: &str) -> bool {
    is_monster(name)
        || matches!(
            name.strip_prefix("minecraft:").unwrap_or(name),
            "ender_dragon" | "ghast" | "hoglin" | "magma_cube" | "phantom" | "shulker" | "slime"
        )
}

/// `instanceof Animal` (`net.minecraft.world.entity.animal.Animal`): every
/// vanilla entity type whose class extends `Animal`, directly or through
/// `TamableAnimal`, `ShoulderRidingEntity`, `AbstractHorse`,
/// `AbstractChestedHorse`, `AbstractNautilus`, `AbstractCow`, `Camel`,
/// `CamelHusk` or `Llama`. The list is the class tree under
///  mapped through
/// `EntityTypes`:
/// `Armadillo`, `Axolotl`, `Bee`, `Camel`, `CamelHusk`, `Cat` (via
/// ), `Chicken`, `Cow`, `Donkey`, `Fox`
/// `Frog`, `Goat`, `HappyGhast`, `Hoglin`
/// (`extends Animal implements Enemy`),
/// `Horse`, `Llama`, `Mule`, `MushroomCow`, `Nautilus`, `Ocelot`,
/// `Panda`, `Parrot` (via ), `Pig`
/// `PolarBear`, `Rabbit`, `Sheep`,
/// `SkeletonHorse`, `Sniffer`, `Strider`
/// `TraderLlama`, `Turtle`, `Wolf`,
/// `ZombieHorse`, `ZombieNautilus`.
///
/// Not in the set: `Allay`, `Bat`, the fish and squid (`WaterAnimal` is a
/// `PathfinderMob`, not an `Animal`), the golems (`AbstractGolem extends
/// PathfinderMob`) and the villager family. Unlike a mob-variant check this is
/// the vanilla class, not the Bukkit `Animals` interface: `Hoglin` and
/// `Strider` are `Animals` too (craft classes `CraftHoglin`/`CraftStrider`
/// extend `CraftAnimals`), while a `WanderingTrader` is not.
pub fn is_animal(name: &str) -> bool {
    matches!(
        name.strip_prefix("minecraft:").unwrap_or(name),
        "armadillo"
            | "axolotl"
            | "bee"
            | "camel"
            | "camel_husk"
            | "cat"
            | "chicken"
            | "cow"
            | "donkey"
            | "fox"
            | "frog"
            | "goat"
            | "happy_ghast"
            | "hoglin"
            | "horse"
            | "llama"
            | "mule"
            | "mooshroom"
            | "nautilus"
            | "ocelot"
            | "panda"
            | "parrot"
            | "pig"
            | "polar_bear"
            | "rabbit"
            | "sheep"
            | "skeleton_horse"
            | "sniffer"
            | "strider"
            | "trader_llama"
            | "turtle"
            | "wolf"
            | "zombie_horse"
            | "zombie_nautilus"
    )
}

#[cfg(test)]
mod tests {
    use super::{is_animal, is_enemy, is_monster};

    #[test]
    fn monster_and_enemy_classifiers() {
        assert!(is_monster("minecraft:zombie"));
        assert!(is_monster("zombie"));
        assert!(!is_monster("minecraft:pig"));
        assert!(is_enemy("minecraft:hoglin"));
        assert!(is_enemy("minecraft:slime"));
        assert!(!is_enemy("minecraft:pig"));
        // `Hoglin extends Animal implements Enemy`: both sets.
        assert!(is_animal("minecraft:hoglin") && is_enemy("minecraft:hoglin"));
    }

    #[test]
    fn animal_is_the_vanilla_animal_class() {
        assert!(is_animal("minecraft:pig"));
        assert!(is_animal("pig"));
        assert!(is_animal("minecraft:mooshroom"));
        assert!(is_animal("minecraft:trader_llama"));
        assert!(is_animal("minecraft:camel_husk"));
        // `WaterAnimal` is a `PathfinderMob`, not an `Animal`.
        assert!(!is_animal("minecraft:cod"));
        assert!(!is_animal("minecraft:squid"));
        // `AbstractGolem extends PathfinderMob`.
        assert!(!is_animal("minecraft:iron_golem"));
        assert!(!is_animal("minecraft:snow_golem"));
        // `Allay extends PathfinderMob`, `Bat extends AmbientCreature`.
        assert!(!is_animal("minecraft:allay"));
        assert!(!is_animal("minecraft:bat"));
        // The villager family is not `Animal` (`Villager`/`WanderingTrader`
        // are `AbstractVillager extends AgeableMob`).
        assert!(!is_animal("minecraft:wandering_trader"));
        assert!(!is_animal("minecraft:villager"));
    }
}
