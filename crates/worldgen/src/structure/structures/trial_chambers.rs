//! `minecraft:trial_chambers` — a plain `minecraft:jigsaw` structure
//! (`worldgen/structure/trial_chambers.json`), not a dedicated Java class
//! (26.1.2 has no `TrialChambersStructure`).
//!
//! Config:
//! - `start_pool`: `minecraft:trial_chambers/chamber/end`, `size` 20 (the
//!   deepest jigsaw structure), `start_height` `minecraft:uniform`
//!   `-40..=-20` absolute, `max_distance_from_center` 116,
//!   `terrain_adaptation` `encapsulate` (116 + 12 = 128 exactly),
//!   `use_expansion_hack` false.
//! - `dimension_padding` 10: the only embedded structure using it
//!   (`JigsawPlacement.isStartTooCloseToWorldHeightLimits`,
//!   `JigsawPlacement`).
//! - `liquid_settings`: `ignore_waterlogging` — the only embedded structure
//!   overriding the `apply_waterlogging` default.
//! - `pool_aliases`: one `minecraft:random_group` (three two-binding groups
//!   choosing skeleton/stray/poison-skeleton ranged + slow_ranged spawners)
//!   and two `minecraft:random` bindings (`spawner/contents/melee`,
//!   `spawner/contents/small_melee`). `PoolAliasLookup.create` resolves them
//!   from the start position and seed (`PoolAliasLookup`).
//!
//! Pools: 47 files under `worldgen/template_pool/trial_chambers/`
//! (191 templates): `chamber/*`, `chambers/end`, `corridor` +
//! `corridor/slices`, `corridors/addon/*`, `atrium`, `decor*`,
//! `chests/*`, `spawner/*` (the alias targets), `empty`, ... Processor
//! lists: `trial_chambers_copper_bulb_degradation` plus inline lists.
//!
//! No `StructureBehavior` implementation here: `make_behavior` routes
//! `"minecraft:jigsaw"` to `JigsawStructure`.
