//! `minecraft:bastion_remnant` — a plain `minecraft:jigsaw` structure
//! (`worldgen/structure/bastion_remnant.json`), not a dedicated Java class
//! (26.1.2 has no `BastionRemnantStructure`).
//!
//! Config:
//! - `start_pool`: `minecraft:bastion/starts`, `size` 6, `start_height`
//!   absolute `33`, `max_distance_from_center` 80, `use_expansion_hack` false,
//!   `terrain_adaptation` absent (NONE, so no 12-block adaptation edge).
//! - No `start_jigsaw_name` (the start is the raw start position), no
//!   `project_start_to_heightmap`, no `dimension_padding`/`pool_aliases`,
//!   `liquid_settings` default. Nether structure: the start height is an
//!   absolute Y inside the nether's `0..128` generation range.
//!
//! Pools: 60 files under `worldgen/template_pool/bastion/` (167 templates),
//! reached through `bastion/starts` — `bastion/blocks/gold`,
//! `bastion/bridge/*`, `bastion/hoglin_stable/*`, `bastion/treasure/*`,
//! `bastion/units/*`, `bastion/mobs/*`. Processor lists: `bridge`, `housing`,
//! `roof`, `entrance_replacement`, `bottom_rampart`, `high_rampart`,
//! `high_wall`, `side_wall_degradation`, `rampart_degradation`,
//! `stable_degradation`, `bastion_generic_degradation`, `treasure_rooms`.
//!
//! No `StructureBehavior` implementation here: `make_behavior` routes
//! `"minecraft:jigsaw"` to `JigsawStructure`.
