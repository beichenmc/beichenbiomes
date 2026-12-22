//! `minecraft:pillager_outpost` — a plain `minecraft:jigsaw` structure
//! (`worldgen/structure/pillager_outpost.json`), not a dedicated Java class
//! (26.1.2 has no `PillagerOutpostStructure`).
//!
//! Config:
//! - `start_pool`: `minecraft:pillager_outpost/base_plates`, `size` 7,
//!   `start_height` absolute `0`, `project_start_to_heightmap`
//!   `WORLD_SURFACE_WG`, `use_expansion_hack` true, `terrain_adaptation`
//!   `beard_thin`, `max_distance_from_center` 80, `spawn_overrides.monster`
//!   (one pillager, bounding box `full`).
//! - The heightmap projection is what makes the outpost sit on the surface:
//!   `JigsawPlacement.addPieces` replaces `bottomY` with
//!   `position.getY() + getFirstFreeHeight(centerX, centerZ, WORLD_SURFACE_WG)`
//!   (`JigsawPlacement`). `use_expansion_hack` grows the
//!   bounding boxes of sub-16-high child elements to fit their child pools
//!   (`JigsawPlacement`).
//!
//! Pools: 4 files under `worldgen/template_pool/pillager_outpost/`
//! (11 templates): `base_plates`, `towers`, `feature_plates`, `features`.
//! Processor lists: `outpost_rot` plus inline lists in `features`.
//!
//! No `StructureBehavior` implementation here: `make_behavior` routes
//! `"minecraft:jigsaw"` to `JigsawStructure`.
