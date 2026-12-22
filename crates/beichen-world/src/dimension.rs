//! `DimensionType` subset — one level's dimension constants
//! (`DimensionType`).
//!
//! Values come from `.vanilla/generated/data/minecraft/dimension_type/*.json`
//! (26.1) plus the matching `worldgen/noise_settings/*.json` `sea_level`
//! (`ChunkGenerator.getSeaLevel` — the `CommonPlayerSpawnInfo.seaLevel`
//! field). The chunk model stores every level on one fixed world-Y range
//! (`mc_world::MIN_Y .. MIN_Y + WORLD_HEIGHT`), so `min_y`/`height` here are
//! *policy* limits: they bound portal placement and the logical build height,
//! not the section array.

use mc_data::math::BlockPos;

use crate::environment::{BedGate, BedRuleSpec};

/// `DimensionType` fields this server reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DimensionSpec {
    /// Synced `minecraft:dimension_type` registry id (`holderRegistry`).
    pub dimension_type: i32,
    /// `ChunkGenerator.getSeaLevel()` (`noise_settings/<settings>.sea_level`):
    /// overworld 63, nether 32, end 0.
    pub sea_level: i32,
    /// `DimensionType.coordinateScale()` — 8.0 for the nether, else 1.0
    /// (`DimensionType:getTeleportationScale` divides the two scales).
    pub coordinate_scale: f64,
    /// Absolute minimum block Y.
    pub min_y: i32,
    /// `min_y + height` (exclusive) — the level's content ceiling.
    pub max_y: i32,
    /// `DimensionType.logicalHeight()` — the buildable band from `min_y`.
    pub logical_height: i32,
    pub has_ceiling: bool,
    pub has_skylight: bool,
    /// `has_fixed_time` — the level ignores `advance_time`.
    pub has_fixed_time: bool,
    /// `has_ender_dragon_fight` (D4 reads it; kept on the spec because it is
    /// part of the dimension type).
    pub has_ender_dragon_fight: bool,
    /// `EnvironmentAttributes.BED_RULE` and `STRAW_BED_RULE` of the dimension type
    /// (`dimension_type/<id>.json`); read per block by `gameplay/sleep.rs`
    /// (`BedRule`, `AbstractBedBlock.getBedRule`).
    pub bed_rule: BedRuleSpec,
    pub straw_bed_rule: BedRuleSpec,
    /// `EnvironmentAttributes.RESPAWN_ANCHOR_WORKS`
    /// (`RespawnAnchorBlock.canSetSpawn`; nether only in vanilla data).
    pub respawn_anchor_works: bool,
    /// `EnvironmentAttributes.WATER_EVAPORATES`
    /// (`BucketItem.emptyContents` fizz; nether only).
    pub water_evaporates: bool,
    /// `EnvironmentAttributes.FAST_LAVA` — lava flows at water cadence
    /// (`LavaFluid.isFastLava`: tick 10 / dropOff 1 / slopeFindDistance 4;
    /// nether only).
    pub fast_lava: bool,
    /// `DimensionType.infiniburn` as the `FireBlock.tick` tag it names (`infiniburn_overworld`, `_nether` or `_end`):
    /// the blocks fire never burns out on (`FireBlock`).
    pub infiniburn_tag: &'static str,
    /// Whether this level's folder owns a `level.dat` (overworld only in the
    /// 26.1 layout).
    pub owns_level_dat: bool,
    /// `DimensionType.ambientLight` — the constant light floor
    /// (`LevelReader.getPathfindingCostFromLightLevels` lerps by it);
    /// nether 0.1, everything else 0 (`dimension_type/<id>.json`).
    pub ambient_light: f32,
    /// `DimensionType.monsterSpawnBlockLightLimit`
    /// (`Monster.isDarkEnoughToSpawn`, `Monster`): monster
    /// spawns refuse when block light exceeds this (and the check is
    /// skipped entirely at 15). Overworld/end 0, nether 15.
    pub monster_spawn_block_light_limit: i32,
    /// `DimensionType.monsterSpawnLightTest` — the uniform int-provider
    /// bounds `monster_spawn_light_level` (`isDarkEnoughToSpawn` samples
    /// `nextInt(min, max+1)`); overworld/end `uniform(0,7)` → `(0, 8)`,
    /// nether constant `7` → `(7, 8)`.
    pub monster_spawn_light_min: i32,
    pub monster_spawn_light_max_exclusive: i32,
    /// `EnvironmentAttributes.PIGLINS_ZOMBIFY` (`EnvironmentAttributes`, default
    /// true): piglins and hoglins convert in this dimension. The nether sets it false.
    pub piglins_zombify: bool,
    /// Whether the dimension type's `timelines` tag runs the `minecraft:day` track:
    /// `#minecraft:in_overworld` holds `day`, `moon` and `early_game`; `in_end` and
    /// `in_nether` hold only `#universal` (`tags/timeline/*.json`). Day-driven
    /// attributes such as `MONSTERS_BURN` (`Mob.isSunBurnTick`) stay at their
    /// default elsewhere.
    pub day_timeline: bool,
    /// Whether Nether portals can be ignited in a level of this dimension type
    /// (`overworld`, `overworld_caves`, and `the_nether`; false for `the_end`).
    pub in_portal_dimension: bool,
}
impl DimensionSpec {
    /// The dimension type for `id`, read from the vanilla corpus through
    /// `environment::dimension_type` (`assets/dimension_types.json`). Only the sea level
    /// is not a dimension-type field: it comes from `noise_settings` and stays here.
    /// The `dimension_type` id is the synced registry's (overworld 0, overworld_caves 1,
    /// the_end 2, the_nether 3); the Respawn/Login `CommonPlayerSpawnInfo.dimension_type`
    /// is this id. Unknown ids get overworld values (custom datapack dimensions are not
    /// loaded until W11's runtime registries).
    pub fn for_dimension(id: &str) -> DimensionSpec {
        Self::for_dimension_with_set(id, None)
    }

    /// Resolve a dimension's spec using an optional datapack [`mc_data::registry_set::RegistrySet`]
    /// overlay (checking pack-defined/replaced `dimension_type` JSON and resolving the
    /// overlaid synced `minecraft:dimension_type` wire id).
    pub fn for_dimension_with_set(
        id: &str,
        set: Option<&mc_data::registry_set::RegistrySet>,
    ) -> DimensionSpec {
        if let Some(spec) = Self::for_dimension_type_with_set(id, set) {
            return spec;
        }
        Self::for_dimension_type_with_set("minecraft:overworld", set)
            .unwrap_or_else(|| Self::for_type("minecraft:overworld"))
    }

    /// The spec of a named vanilla dimension type (`minecraft:the_end`, any corpus id), or None
    /// when `type_id` is not a dimension type. A typed level takes its sky, height, ambient light
    /// and sea level from this, whatever its own key is.
    pub fn for_dimension_type(type_id: &str) -> Option<DimensionSpec> {
        Self::for_dimension_type_with_set(type_id, None)
    }

    /// Resolve a named dimension type from the installed [`mc_data::registry_set::RegistrySet`]
    /// first (so pack-added and pack-replaced dimension types override heights, ambient light,
    /// monster spawn bounds, and synced wire id), falling back to the vanilla corpus.
    pub fn for_dimension_type_with_set(
        type_id: &str,
        set: Option<&mc_data::registry_set::RegistrySet>,
    ) -> Option<DimensionSpec> {
        let overlay_doc: Option<serde_json::Value> = set
            .and_then(|s| s.json("dimension_type", type_id))
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
        let wire_id = set
            .and_then(|s| s.synced_registry("minecraft:dimension_type"))
            .and_then(|reg| reg.entries.iter().position(|e| e == type_id))
            .map(|i| i as i32);
        if let Some(val) = overlay_doc {
            return Some(Self::from_json(type_id, &val, wire_id));
        }
        if let Some(t) = crate::environment::dimension_type(type_id) {
            return Some(Self::from_json(type_id, t, wire_id));
        }
        // Zero-asset checkouts have no extracted corpus (`dimension_types.json`
        // is gitignored generated data). The four vanilla dimension types are
        // fixed protocol facts — the same values the corpus carries — so fall
        // back to them instead of panicking (`for_type`'s old `expect`).
        Self::builtin(type_id, wire_id)
    }

    /// The spec of the corpus dimension type `key` (checked by the callers above).
    fn for_type(key: &str) -> DimensionSpec {
        Self::builtin(key, None)
            .or_else(|| Self::builtin("minecraft:overworld", None))
            .expect("the builtin overworld spec exists")
    }

    /// Built-in spec for a vanilla dimension type, used only when the extracted
    /// corpus is absent. Values match the corpus `dimension_type/*.json` facts
    /// the corpus tests pin (heights, ambient light, spawn-light bounds, bed /
    /// respawn-anchor / fluid rules); a present corpus always wins above.
    fn builtin(key: &str, overlay_wire_id: Option<i32>) -> Option<DimensionSpec> {
        const EXPLODING_BED: BedRuleSpec = BedRuleSpec {
            can_sleep: BedGate::Never,
            can_set_spawn: BedGate::Never,
            destroy_on_use: true,
            destroy_on_leave: false,
            error_message: None,
        };
        let mut spec = match key {
            "minecraft:overworld" | "minecraft:overworld_caves" => DimensionSpec {
                dimension_type: if key == "minecraft:overworld_caves" { 1 } else { 0 },
                sea_level: 63,
                coordinate_scale: 1.0,
                min_y: -64,
                max_y: 320,
                logical_height: 384,
                has_ceiling: key == "minecraft:overworld_caves",
                has_skylight: true,
                has_fixed_time: false,
                has_ender_dragon_fight: false,
                bed_rule: BedRuleSpec::CAN_SLEEP_WHEN_DARK,
                straw_bed_rule: BedRuleSpec::DESTROY_ON_LEAVE,
                respawn_anchor_works: false,
                water_evaporates: false,
                fast_lava: false,
                infiniburn_tag: "infiniburn_overworld",
                owns_level_dat: true,
                ambient_light: 0.0,
                monster_spawn_block_light_limit: 0,
                monster_spawn_light_min: 0,
                monster_spawn_light_max_exclusive: 8,
                piglins_zombify: true,
                day_timeline: true,
                in_portal_dimension: true,
            },
            "minecraft:the_end" => DimensionSpec {
                dimension_type: 2,
                sea_level: 0,
                coordinate_scale: 1.0,
                min_y: 0,
                max_y: 256,
                logical_height: 256,
                has_ceiling: false,
                has_skylight: true,
                has_fixed_time: true,
                has_ender_dragon_fight: true,
                bed_rule: EXPLODING_BED,
                straw_bed_rule: EXPLODING_BED,
                respawn_anchor_works: false,
                water_evaporates: false,
                fast_lava: false,
                infiniburn_tag: "infiniburn_end",
                owns_level_dat: false,
                ambient_light: 0.25,
                monster_spawn_block_light_limit: 0,
                monster_spawn_light_min: 15,
                monster_spawn_light_max_exclusive: 16,
                piglins_zombify: true,
                day_timeline: false,
                in_portal_dimension: false,
            },
            "minecraft:the_nether" => DimensionSpec {
                dimension_type: 3,
                sea_level: 32,
                coordinate_scale: 8.0,
                min_y: 0,
                max_y: 256,
                logical_height: 128,
                has_ceiling: true,
                has_skylight: false,
                has_fixed_time: true,
                has_ender_dragon_fight: false,
                bed_rule: EXPLODING_BED,
                straw_bed_rule: EXPLODING_BED,
                respawn_anchor_works: true,
                water_evaporates: true,
                fast_lava: true,
                infiniburn_tag: "infiniburn_nether",
                owns_level_dat: false,
                ambient_light: 0.1,
                monster_spawn_block_light_limit: 15,
                monster_spawn_light_min: 7,
                monster_spawn_light_max_exclusive: 8,
                piglins_zombify: false,
                day_timeline: false,
                in_portal_dimension: true,
            },
            _ => return None,
        };
        if let Some(wire_id) = overlay_wire_id {
            spec.dimension_type = wire_id;
        }
        Some(spec)
    }

    fn from_json(key: &str, t: &serde_json::Value, overlay_wire_id: Option<i32>) -> DimensionSpec {
        let int = |name: &str, default: i32| {
            t.get(name)
                .and_then(serde_json::Value::as_i64)
                .map(|v| v as i32)
                .unwrap_or(default)
        };
        let flag = |name: &str| {
            t.get(name)
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
        };
        let ms = t.get("monster_settings").and_then(serde_json::Value::as_object);
        let spawn_light = t
            .get("monster_spawn_light_level")
            .or_else(|| ms.and_then(|m| m.get("monster_spawn_light_level")));
        // `monster_spawn_light_level`: a constant, or a `uniform` with inclusive bounds.
        let (monster_spawn_light_min, monster_spawn_light_max_exclusive) =
            match spawn_light.and_then(serde_json::Value::as_object) {
                Some(uniform) => {
                    let min_i = uniform
                        .get("min_inclusive")
                        .and_then(serde_json::Value::as_i64)
                        .unwrap_or(0) as i32;
                    let max_i = uniform
                        .get("max_inclusive")
                        .and_then(serde_json::Value::as_i64)
                        .unwrap_or(7) as i32;
                    (min_i, max_i + 1)
                }
                None => {
                    let constant = spawn_light
                        .and_then(serde_json::Value::as_i64)
                        .unwrap_or(0) as i32;
                    (constant, constant + 1)
                }
            };
        let block_light_limit = t
            .get("monster_spawn_block_light_limit")
            .or_else(|| ms.and_then(|m| m.get("monster_spawn_block_light_limit")))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0) as i32;
        let min_y = int("min_y", -64);
        let height = int("height", 384).max(16);
        let logical_height = int("logical_height", height).clamp(0, height);
        let attrs = t.get("attributes").and_then(serde_json::Value::as_object);
        let attr_bool = |name: &str, default: bool| -> bool {
            let full = format!("minecraft:gameplay/{name}");
            attrs
                .and_then(|m| m.get(&full).or_else(|| m.get(name)))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or_else(|| crate::environment::bool_attribute(key, name, default))
        };
        let mut spec = DimensionSpec {
            dimension_type: 0,
            sea_level: match key {
                "minecraft:the_nether" => 32,
                "minecraft:the_end" => 0,
                _ => 63,
            },
            coordinate_scale: t["coordinate_scale"].as_f64().unwrap_or(1.0),
            min_y,
            max_y: min_y + height,
            logical_height,
            has_ceiling: flag("has_ceiling"),
            has_skylight: flag("has_skylight"),
            has_fixed_time: flag("has_fixed_time"),
            has_ender_dragon_fight: flag("has_ender_dragon_fight"),
            bed_rule: crate::environment::bed_rule(key, "bed_rule", BedRuleSpec::CAN_SLEEP_WHEN_DARK),
            straw_bed_rule: crate::environment::bed_rule(key, "straw_bed_rule", BedRuleSpec::DESTROY_ON_LEAVE),
            respawn_anchor_works: attr_bool("respawn_anchor_works", false),
            water_evaporates: attr_bool("water_evaporates", false),
            fast_lava: attr_bool("fast_lava", false),
            infiniburn_tag: match t["infiniburn"].as_str() {
                Some("#minecraft:infiniburn_end") => "infiniburn_end",
                Some("#minecraft:infiniburn_nether") => "infiniburn_nether",
                _ => "infiniburn_overworld",
            },
            piglins_zombify: attr_bool("piglins_zombify", true),
            day_timeline: t["timelines"].as_str() == Some("#minecraft:in_overworld"),
            in_portal_dimension: matches!(
                key,
                "minecraft:overworld" | "minecraft:overworld_caves" | "minecraft:the_nether"
            ),
            owns_level_dat: !matches!(key, "minecraft:the_nether" | "minecraft:the_end"),
            ambient_light: t["ambient_light"].as_f64().unwrap_or(0.0) as f32,
            monster_spawn_block_light_limit: block_light_limit,
            monster_spawn_light_min,
            monster_spawn_light_max_exclusive,
        };
        // `minecraft:dimension_type` is a SYNCED registry: prefer the overlaid
        // registry wire order when a datapack overlay is active, else static.
        spec.dimension_type = overlay_wire_id
            .or_else(|| mc_data::synced::entry_id("minecraft:dimension_type", key).map(|i| i as i32))
            .or_else(|| mc_data::registry::protocol_id("minecraft:dimension_type", key))
            .unwrap_or(spec.dimension_type);
        spec
    }

    /// `DimensionType.getTeleportationScale` pair — the factor between two
    /// levels' coordinate spaces (nether ↔ overworld: 8).
    pub fn teleportation_scale(from: DimensionSpec, to: DimensionSpec) -> f64 {
        from.coordinate_scale / to.coordinate_scale
    }

    /// `PortalForcer.createPortal`'s `maxPlaceableY`:
    /// `min(maxY, minY + logicalHeight - 1)` (`PortalForcer`).
    pub fn max_placeable_y(&self) -> i32 {
        self.max_y.min(self.min_y + self.logical_height - 1)
    }

    /// `DimensionType.minY`/`height` as the chunk model's
    /// `HeightRange` — the level's section/light array shape
    /// (`height` = `max_y - min_y`, the logical height band).
    pub fn height_range(&self) -> mc_world::chunk::HeightRange {
        mc_world::chunk::HeightRange {
            min_y: self.min_y,
            height: (self.max_y - self.min_y) as usize,
        }
    }
}

/// A block position clamped into the world border and the level's build
/// range — `WorldBorder.clampToBounds` for the horizontal pair; `clampVertical`
/// is applied separately by the caller (`PacketUtils`).
pub fn clamp_to_vertical_bounds(spec: DimensionSpec, mut pos: BlockPos) -> BlockPos {
    pos.y = pos.y.clamp(spec.min_y, spec.max_y - 1);
    pos
}

#[cfg(test)]
mod corpus_tests {
    use super::*;

    /// The end's `monster_spawn_light_level` is the constant 15 and its `ambient_light` is
    /// 0.25 (`dimension_type/the_end.json`). The overworld constant this replaces gave it
    /// the overworld's 0..=7 and 0.0, so end monsters spawned in darkness only.
    #[test]
    fn the_end_spawns_monsters_at_full_light_with_its_own_ambient_light() {
        let end = DimensionSpec::for_dimension("minecraft:the_end");
        assert_eq!((end.monster_spawn_light_min, end.monster_spawn_light_max_exclusive), (15, 16));
        assert_eq!(end.ambient_light, 0.25);
        assert_eq!(end.monster_spawn_block_light_limit, 0);
        assert!(end.has_ender_dragon_fight && end.has_fixed_time && end.has_skylight);
        assert!(end.bed_rule.destroy_on_use && end.straw_bed_rule.destroy_on_use && !end.respawn_anchor_works);
        assert!(!end.water_evaporates && !end.fast_lava);
        assert_eq!((end.min_y, end.max_y, end.logical_height, end.sea_level), (0, 256, 256, 0));
        assert!(!end.owns_level_dat);
    }

    #[test]
    fn the_nether_keeps_its_fixed_fluid_and_bed_rules() {
        let nether = DimensionSpec::for_dimension("minecraft:the_nether");
        assert_eq!((nether.monster_spawn_light_min, nether.monster_spawn_light_max_exclusive), (7, 8));
        assert_eq!(nether.monster_spawn_block_light_limit, 15);
        assert_eq!(nether.ambient_light, 0.1);
        assert!(nether.bed_rule.destroy_on_use && nether.straw_bed_rule.destroy_on_use && nether.respawn_anchor_works);
        assert!(nether.water_evaporates && nether.fast_lava);
        assert!(!nether.has_skylight && nether.has_ceiling && nether.has_fixed_time);
        assert_eq!((nether.min_y, nether.max_y, nether.logical_height, nether.sea_level), (0, 256, 128, 32));
        assert_eq!(nether.coordinate_scale, 8.0);
        assert_eq!(nether.dimension_type, 3, "the synced id of the_nether");
    }

    #[test]
    fn the_overworld_and_its_caves_keep_their_values() {
        let over = DimensionSpec::for_dimension("minecraft:overworld");
        assert_eq!((over.monster_spawn_light_min, over.monster_spawn_light_max_exclusive), (0, 8), "uniform 0..=7");
        assert_eq!(over.ambient_light, 0.0);
        assert!(!over.bed_rule.destroy_on_use && !over.respawn_anchor_works && !over.water_evaporates && !over.fast_lava);
        assert!(over.straw_bed_rule.destroy_on_leave && !over.straw_bed_rule.destroy_on_use);
        assert!(over.has_skylight && !over.has_fixed_time && !over.has_ender_dragon_fight);
        assert_eq!((over.min_y, over.max_y, over.logical_height, over.sea_level), (-64, 320, 384, 63));
        assert!(over.owns_level_dat);
        assert_eq!(over.dimension_type, 0);
        let caves = DimensionSpec::for_dimension("minecraft:overworld_caves");
        assert!(caves.has_ceiling && caves.owns_level_dat && caves.sea_level == 63);
        assert_eq!(caves.dimension_type, 1);
    }

    /// An id the corpus does not know gets the overworld shape, as before.
    #[test]
    fn an_unknown_dimension_gets_overworld_values() {
        let unknown = DimensionSpec::for_dimension("minecraft:custom_pack_world");
        assert_eq!(unknown, DimensionSpec::for_dimension("minecraft:overworld"));
    }

    /// The old check was `!has_ceiling`, which made `overworld_caves` (a ceiling, the
    /// overworld's attributes) a dimension where piglins never converted. The attribute
    /// defaults to true and only the nether sets it false.
    #[test]
    fn piglins_zombify_follows_the_dimension_layer_not_the_ceiling() {
        assert!(!DimensionSpec::for_dimension("minecraft:the_nether").piglins_zombify);
        assert!(DimensionSpec::for_dimension("minecraft:overworld").piglins_zombify);
        assert!(DimensionSpec::for_dimension("minecraft:overworld_caves").piglins_zombify);
        assert!(DimensionSpec::for_dimension("minecraft:the_end").piglins_zombify);
    }

    #[test]
    fn in_portal_dimension_allows_overworld_and_nether_types_only() {
        assert!(DimensionSpec::for_dimension("minecraft:overworld").in_portal_dimension);
        assert!(DimensionSpec::for_dimension("minecraft:overworld_caves").in_portal_dimension);
        assert!(DimensionSpec::for_dimension("minecraft:the_nether").in_portal_dimension);
        assert!(DimensionSpec::for_dimension("minecraft:pve_overworld").in_portal_dimension);
        assert!(!DimensionSpec::for_dimension("minecraft:the_end").in_portal_dimension);
    }
}
