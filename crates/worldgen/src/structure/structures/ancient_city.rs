//! `minecraft:ancient_city` — a plain `minecraft:jigsaw` structure
//! (`worldgen/structure/ancient_city.json`), not a dedicated Java class
//! (26.1.2 has no `AncientCityStructure`; the class list in
//! `structure/structures/**` contains no ancient-city type).
//!
//! Config (the `JigsawStructure` fields this port parses):
//! - `start_pool`: `minecraft:ancient_city/city_center`, `size` 7,
//!   `start_height` absolute `-27`, `max_distance_from_center` 116,
//!   `use_expansion_hack` false, `terrain_adaptation` `beard_box`
//!   (so `verifyRange`'s 12-block adaptation edge applies: 116 + 12 = 128).
//! - `start_jigsaw_name`: `minecraft:city_anchor` — the only embedded
//!   structure that uses it (`JigsawPlacement.getRandomNamedJigsaw`,
//!   `JigsawPlacement`), anchoring the city centre on that
//!   template jigsaw instead of the raw start position.
//! - No `project_start_to_heightmap`, no `dimension_padding` (defaults to
//!   `DimensionPadding.ZERO`), no `pool_aliases`, `liquid_settings` default.
//!
//! Pools (7 files under `worldgen/template_pool/ancient_city/`, 58 templates):
//! `city_center`, `city_center/walls`, `city/entrance`, `walls`,
//! `walls/no_corners`, `structures`, `sculk` — the last one carries the
//! `minecraft:sculk_patch_ancient_city` `feature_pool_element`.
//! Processor lists: `ancient_city_start_degradation`,
//! `ancient_city_generic_degradation`, `ancient_city_walls_degradation`.
//!
//! Everything is data; there is no `StructureBehavior` implementation here on
//! purpose — the registry's `make_behavior` dispatch routes
//! `"minecraft:jigsaw"` to `JigsawStructure`.
