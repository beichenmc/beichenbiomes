//! `minecraft:trail_ruins` — a plain `minecraft:jigsaw` structure
//! (`worldgen/structure/trail_ruins.json`), not a dedicated Java class
//! (26.1.2 has no `TrailRuinsStructure`).
//!
//! Config:
//! - `start_pool`: `minecraft:trail_ruins/tower`, `size` 7, `start_height`
//!   absolute `-15`, `project_start_to_heightmap` `WORLD_SURFACE_WG`,
//!   `terrain_adaptation` `bury`, `use_expansion_hack` false,
//!   `max_distance_from_center` 80.
//! - `bury` adds the 12-block adaptation edge for `verifyRange`
//!   (80 + 12 = 92 ≤ 128) and makes `StructureStart.getBoundingBox` inflate
//!   by 12 (`Structure`); `bury` also drives the beardifier.
//! - The start height is a plain `absolute` anchor: no embedded structure in
//!   26.1.2 uses a `trapezoid` `start_height` (only `absolute` and, for trial
//!   chambers, `uniform` appear), though `HeightProvider` supports it.
//!
//! Pools: 7 files under `worldgen/template_pool/trail_ruins/` (84 templates):
//! `tower`, `tower/tower_top`, `tower/additions`, `buildings`,
//! `buildings/grouped`, `roads`, `decor`. Processor lists:
//! `trail_ruins_houses_archaeology`, `trail_ruins_roads_archaeology`,
//! `trail_ruins_tower_top_archaeology` (the archaeology brushable-block
//! replacement rules).
//!
//! No `StructureBehavior` implementation here: `make_behavior` routes
//! `"minecraft:jigsaw"` to `JigsawStructure`.
