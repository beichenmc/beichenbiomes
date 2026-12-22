//! Runtime loader and storage for extracted Minecraft data tables (`OnceLock<DataStore>`).
//!
//! Replaces compile-time `build.rs` binary blobs with one-time runtime decoding from
//! `$BEICHEN_DATA_DIR` / `./vanilla-data/` while preserving flat array/slice lookups
//! and `&'static` table signatures across `mc-data`.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};

use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;

use crate::block::{BlockRecord, BlockStatePhysics, PushReaction};
use crate::entity::EntityTypeRecord;
use crate::item::ItemRecord;
use crate::math::Aabb;
use crate::registry::RegistryTable;
use crate::runtime::{DataError, resolve_data_dir, resolve_data_file};
use crate::synced::{SyncedLookup, SyncedRegistry};
use crate::tags::{SortedTagRegistry, TagRegistry};

pub(crate) struct BlockTables {
    pub blocks: Vec<BlockRecord>,
    pub blocks_by_name: Vec<(&'static str, u16)>,
    pub blocks_by_item: FxHashMap<&'static str, u16>,
}

pub(crate) struct ItemTables {
    pub items: Vec<ItemRecord>,
    pub by_name: &'static [(&'static str, u16)],
}

pub(crate) struct EntityTables {
    pub entities: Vec<EntityTypeRecord>,
    pub by_name: &'static [(&'static str, u16)],
}

pub(crate) struct EntityDataTables {
    pub layouts: FxHashMap<&'static str, &'static [(u8, u8)]>,
    pub classes: FxHashMap<&'static str, &'static [&'static str]>,
    pub mobs: FxHashSet<&'static str>,
}

pub(crate) struct DatapackIdTables {
    pub loot_table: &'static [&'static str],
    pub predicate: &'static [&'static str],
    pub recipe: &'static [&'static str],
    pub dialog: &'static [&'static str],
    pub worldgen_feature: &'static [&'static str],
    pub worldgen_template_pool: &'static [&'static str],
}

pub(crate) struct DataStore {
    pub state_count: usize,
    pub block_count: usize,
    pub item_count: usize,
    pub entity_count: usize,
    pub instruments: &'static [&'static str],
    pub sound_types: &'static [&'static str],
    pub state_block: &'static [u16],
    pub shape_idx: &'static [u16],
    pub collision_idx: &'static [u16],
    pub occlusion_idx: &'static [u16],
    pub shape_ranges: &'static [(u32, u32)],
    pub shape_flat: &'static [Aabb],
    pub state_physics_idx: &'static [u16],
    pub physics_unique: &'static [BlockStatePhysics],
    pub block_tables: BlockTables,
    pub item_tables: ItemTables,
    pub item_components: Vec<Option<&'static str>>,
    pub entity_tables: EntityTables,
    pub entity_data: EntityDataTables,
    pub registries: Vec<RegistryTable>,
    pub synced_registries: Vec<(&'static str, &'static [&'static str])>,
    pub synced_all: Vec<SyncedRegistry>,
    pub synced_by_name: Vec<SyncedLookup>,
    pub tags_all: Vec<TagRegistry>,
    pub tags_sorted: Vec<SortedTagRegistry>,
    pub block_transformer_json: Vec<(&'static str, &'static str)>,
    pub command_roots: &'static [&'static str],
    pub datapack_ids: DatapackIdTables,
}

static STORE: OnceLock<DataStore> = OnceLock::new();

pub(crate) fn is_initialized() -> bool {
    STORE.get().is_some()
}

pub(crate) fn init_from_dir(base_dir: &Path) -> Result<(), DataError> {
    if STORE.get().is_some() {
        return Ok(());
    }
    let loaded = DataStore::load(base_dir)?;
    let _ = STORE.set(loaded);
    Ok(())
}

#[inline]
pub(crate) fn store() -> &'static DataStore {
    STORE.get_or_init(|| {
        let dir = resolve_data_dir().unwrap_or_else(|e| panic!("{e}"));
        DataStore::load(&dir).unwrap_or_else(|e| panic!("{e}"))
    })
}

/// All registries sorted by name (`registry::ALL`).
pub static REGISTRIES: LazyLock<&'static [RegistryTable]> =
    LazyLock::new(|| store().registries.as_slice());

/// `(registry key, entry names in network order)` — `synced::REGISTRIES`.
pub static SYNCED_REGISTRIES: LazyLock<&'static [(&'static str, &'static [&'static str])]> =
    LazyLock::new(|| store().synced_registries.as_slice());

/// All synchronized registries in send order (`synced::ALL`).
pub static SYNCED_ALL: LazyLock<&'static [SyncedRegistry]> =
    LazyLock::new(|| store().synced_all.as_slice());

/// Sorted entry-name lookup per synced registry (`synced::entry_id`).
pub(crate) static SYNCED_BY_NAME: LazyLock<&'static [SyncedLookup]> =
    LazyLock::new(|| store().synced_by_name.as_slice());

/// All tag registries, network order (`tags::ALL`).
pub static TAGS_ALL: LazyLock<&'static [TagRegistry]> =
    LazyLock::new(|| store().tags_all.as_slice());

/// Sorted tag tables for membership checks (`tags::sorted`/`contains`).
pub(crate) static TAGS_SORTED: LazyLock<&'static [SortedTagRegistry]> =
    LazyLock::new(|| store().tags_sorted.as_slice());

// ---------------------------------------------------------------------------
// Loader
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Interner {
    map: FxHashMap<String, &'static str>,
}

impl Interner {
    fn intern(&mut self, s: &str) -> &'static str {
        if let Some(&existing) = self.map.get(s) {
            return existing;
        }
        let leaked: &'static str = Box::leak(s.to_owned().into_boxed_str());
        self.map.insert(s.to_owned(), leaked);
        leaked
    }

    fn opt(&mut self, v: &Value) -> Option<&'static str> {
        v.as_str().map(|x| self.intern(x))
    }
}

fn as_str(v: &Value, ctx: &str) -> Result<&'static str, DataError> {
    let _ = v;
    Err(DataError(format!("internal error in {ctx}")))
}

fn s<'a>(v: &'a Value, ctx: &str) -> Result<&'a str, DataError> {
    v.as_str()
        .ok_or_else(|| DataError(format!("expected string in {ctx}")))
}

fn f(v: &Value, ctx: &str) -> Result<f32, DataError> {
    v.as_f64()
        .map(|n| n as f32)
        .ok_or_else(|| DataError(format!("expected number in {ctx}")))
}

fn i(v: &Value, ctx: &str) -> Result<i64, DataError> {
    v.as_i64()
        .ok_or_else(|| DataError(format!("expected integer in {ctx}")))
}

fn b(v: &Value, ctx: &str) -> Result<bool, DataError> {
    v.as_bool()
        .ok_or_else(|| DataError(format!("expected boolean in {ctx}")))
}

fn read_json(base_dir: &Path, rel: &str) -> Result<Value, DataError> {
    let path = resolve_data_file(base_dir, rel)?;
    let text = fs::read_to_string(&path)
        .map_err(|e| DataError(format!("reading {}: {e}", path.display())))?;
    serde_json::from_str(&text)
        .map_err(|e| DataError(format!("parsing {}: {e}", path.display())))
}

fn read_lines_static(
    base_dir: &Path,
    rel: &str,
    intern: &mut Interner,
) -> Result<&'static [&'static str], DataError> {
    let path = resolve_data_file(base_dir, rel)?;
    let text = fs::read_to_string(&path)
        .map_err(|e| DataError(format!("reading {}: {e}", path.display())))?;
    let rows: Vec<&'static str> = text.lines().map(|l| intern.intern(l)).collect();
    Ok(rows.leak())
}

const WATER_RESCHEDULE_CLASSES: &[&str] = &[
    "AmethystClusterBlock",
    "BarrierBlock",
    "BaseCoralFanBlock",
    "BaseCoralPlantBlock",
    "BaseCoralWallFanBlock",
    "BigDripleafBlock",
    "BigDripleafStemBlock",
    "CalibratedSculkSensorBlock",
    "CampfireBlock",
    "CandleBlock",
    "CaveVinesBlock",
    "CaveVinesPlantBlock",
    "CeilingHangingSignBlock",
    "ChainBlock",
    "ChestBlock",
    "ConduitBlock",
    "CopperChestBlock",
    "CopperGolemStatueBlock",
    "CoralFanBlock",
    "CoralPlantBlock",
    "CoralWallFanBlock",
    "DecoratedPotBlock",
    "DetectorRailBlock",
    "DriedGhastBlock",
    "EnderChestBlock",
    "FenceBlock",
    "GlowLichenBlock",
    "HangingRootsBlock",
    "HeavyCoreBlock",
    "IronBarsBlock",
    "KelpBlock",
    "KelpPlantBlock",
    "LadderBlock",
    "LanternBlock",
    "LeavesBlock",
    "LightBlock",
    "LightningRodBlock",
    "MangroveLeavesBlock",
    "MangrovePropaguleBlock",
    "MangroveRootsBlock",
    "MultifaceBlock",
    "PointedDripstoneBlock",
    "PoweredRailBlock",
    "RailBlock",
    "ScaffoldingBlock",
    "SculkSensorBlock",
    "SculkShriekerBlock",
    "SculkVeinBlock",
    "SeaPickleBlock",
    "ShelfBlock",
    "SlabBlock",
    "SmallDripleafBlock",
    "StainedGlassPaneBlock",
    "StairBlock",
    "StandingSignBlock",
    "SulfurSpikeBlock",
    "TintedParticleLeavesBlock",
    "TrapDoorBlock",
    "TrappedChestBlock",
    "TwistingVinesBlock",
    "TwistingVinesPlantBlock",
    "UntintedParticleLeavesBlock",
    "WallBlock",
    "WallHangingSignBlock",
    "WallSignBlock",
    "WaterloggedTransparentBlock",
    "WeatheringCopperBarsBlock",
    "WeatheringCopperChainBlock",
    "WeatheringCopperChestBlock",
    "WeatheringCopperGolemStatueBlock",
    "WeatheringCopperGrateBlock",
    "WeatheringCopperSlabBlock",
    "WeatheringCopperStairBlock",
    "WeatheringCopperTrapDoorBlock",
    "WeatheringLanternBlock",
    "WeatheringLightningRodBlock",
    "WeepingVinesBlock",
    "WeepingVinesPlantBlock",
];

fn reschedules_water_on_shape(blk: &Value) -> bool {
    let class = blk["class"].as_str().unwrap_or("");
    let simple = class.rsplit('.').next().unwrap_or("");
    WATER_RESCHEDULE_CLASSES.contains(&simple)
}

impl DataStore {
    pub(crate) fn load(base_dir: &Path) -> Result<Self, DataError> {
        if let Some(cached) = crate::mmap_cache::try_load(base_dir) {
            return Ok(cached);
        }
        let store = Self::load_from_json(base_dir)?;
        crate::mmap_cache::try_write(base_dir, &store);
        Ok(store)
    }

    pub(crate) fn load_from_json(base_dir: &Path) -> Result<Self, DataError> {
        let mut intern = Interner::default();
        let _ = as_str;

        // Parse each JSON file one at a time and drop its temporary DOM
        // immediately after conversion so we never hold 8 simultaneous DOMs
        // in memory at startup (I1).
        let (registries, fluid_ids) = {
            let registries_json = read_json(base_dir, "registries.json")?;
            let fluid_entries = registries_json["minecraft:fluid"]["entries"]
                .as_object()
                .ok_or_else(|| {
                    DataError("registries.json: missing minecraft:fluid entries".into())
                })?;
            let mut fluid_ids: HashMap<String, i64> = HashMap::with_capacity(fluid_entries.len());
            for (k, v) in fluid_entries {
                fluid_ids.insert(k.clone(), i(&v["protocol_id"], "fluid.protocol_id")?);
            }
            let registries = load_registries(&registries_json, &mut intern)?;
            (registries, fluid_ids)
        };

        let (
            state_count,
            block_count,
            instruments,
            sound_types,
            state_block,
            shape_idx,
            collision_idx,
            occlusion_idx,
            shape_ranges,
            shape_flat,
            state_physics_idx,
            physics_unique,
            block_tables,
        ) = {
            let blocks_json = read_json(base_dir, "blocks.json")?;
            load_blocks(&blocks_json, &fluid_ids, &mut intern)?
        };
        drop(fluid_ids);

        let (item_count, item_tables, item_components) = {
            let items_json = read_json(base_dir, "items.json")?;
            load_items(&items_json, &mut intern)?
        };

        let (entity_count, entity_tables) = {
            let entities_json = read_json(base_dir, "entities.json")?;
            load_entities(&entities_json, &mut intern)?
        };

        let entity_data = {
            let entity_data_json = read_json(base_dir, "entity_data.json")?;
            load_entity_data(&entity_data_json, &mut intern)?
        };

        let (synced_registries, synced_all, synced_by_name) = {
            let synced_json = read_json(base_dir, "synced_registries.json")?;
            load_synced(&synced_json, &mut intern)?
        };

        let (tags_all, tags_sorted) = {
            let tags_json = read_json(base_dir, "tags.json")?;
            load_tags(&tags_json, &mut intern)?
        };

        let block_transformer_json = load_block_transformers(base_dir, &mut intern)?;

        let command_roots = read_lines_static(base_dir, "command_roots.txt", &mut intern)?;
        let datapack_ids = DatapackIdTables {
            loot_table: read_lines_static(base_dir, "datapack_ids/loot_table.txt", &mut intern)?,
            predicate: read_lines_static(base_dir, "datapack_ids/predicate.txt", &mut intern)?,
            recipe: read_lines_static(base_dir, "datapack_ids/recipe.txt", &mut intern)?,
            dialog: read_lines_static(base_dir, "datapack_ids/dialog.txt", &mut intern)?,
            worldgen_feature: read_lines_static(
                base_dir,
                "datapack_ids/worldgen_feature.txt",
                &mut intern,
            )?,
            worldgen_template_pool: read_lines_static(
                base_dir,
                "datapack_ids/worldgen_template_pool.txt",
                &mut intern,
            )?,
        };

        Ok(Self {
            state_count,
            block_count,
            item_count,
            entity_count,
            instruments,
            sound_types,
            state_block,
            shape_idx,
            collision_idx,
            occlusion_idx,
            shape_ranges,
            shape_flat,
            state_physics_idx,
            physics_unique,
            block_tables,
            item_tables,
            item_components,
            entity_tables,
            entity_data,
            registries,
            synced_registries,
            synced_all,
            synced_by_name,
            tags_all,
            tags_sorted,
            block_transformer_json,
            command_roots,
            datapack_ids,
        })
    }
}

/// Bit-exact deduplication key for [`BlockStatePhysics`].
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PhysicsKey {
    destroy_speed: u32,
    explosion_resistance: u32,
    friction: u32,
    speed_factor: u32,
    jump_factor: u32,
    bounce_restitution: u32,
    map_color: u32,
    fl: u32,
    packed_bytes: [u8; 13],
    fluid_type: u16,
}

impl PhysicsKey {
    fn of(p: &BlockStatePhysics, fl: u32) -> Self {
        Self {
            destroy_speed: p.destroy_speed.to_bits(),
            explosion_resistance: p.explosion_resistance.to_bits(),
            friction: p.friction.to_bits(),
            speed_factor: p.speed_factor.to_bits(),
            jump_factor: p.jump_factor.to_bits(),
            bounce_restitution: p.bounce_restitution.to_bits(),
            map_color: p.map_color,
            fl,
            packed_bytes: [
                p.light_emission,
                p.light_dampening,
                p.map_color_id,
                p.push_reaction as u8,
                p.instrument,
                p.sound_type,
                p.sturdy_faces,
                p.sturdy_rigid_faces,
                p.collision_faces,
                p.fluid_amount,
                p.collision_class as u8,
                p.step_on_kind,
                ((p.has_large_collision_shape as u8) << 1) | (p.climbable as u8),
            ],
            fluid_type: p.fluid_type,
        }
    }
}

#[allow(clippy::type_complexity)]
fn load_blocks(
    root: &Value,
    fluid_ids: &HashMap<String, i64>,
    intern: &mut Interner,
) -> Result<
    (
        usize,
        usize,
        &'static [&'static str],
        &'static [&'static str],
        &'static [u16],
        &'static [u16],
        &'static [u16],
        &'static [u16],
        &'static [(u32, u32)],
        &'static [Aabb],
        &'static [u16],
        &'static [BlockStatePhysics],
        BlockTables,
    ),
    DataError,
> {
    let blocks = root["blocks"]
        .as_array()
        .ok_or_else(|| DataError("blocks.json: missing blocks array".into()))?;
    let fields: Vec<&str> = root["state_fields"]
        .as_array()
        .ok_or_else(|| DataError("blocks.json: missing state_fields".into()))?
        .iter()
        .map(|f| s(f, "blocks.state_fields"))
        .collect::<Result<Vec<_>, _>>()?;
    let col = |name: &str| -> Result<usize, DataError> {
        fields
            .iter()
            .position(|&f| f == name)
            .ok_or_else(|| DataError(format!("blocks.json: missing state field {name}")))
    };

    let (
        c_props,
        c_destroy,
        c_resist,
        c_light,
        c_damp,
        c_sky,
        c_occ,
        c_solid,
        c_solidr,
        c_lshape,
        c_bm,
        c_rt,
    ) = (
        col("props")?,
        col("destroy_speed")?,
        col("explosion_resistance")?,
        col("light")?,
        col("light_damp")?,
        col("sky_down")?,
        col("occludes")?,
        col("solid")?,
        col("solid_render")?,
        col("light_shape")?,
        col("blocks_motion")?,
        col("random_tick")?,
    );
    let (
        c_air,
        c_repl,
        c_liq,
        c_lava,
        c_terr,
        c_push,
        c_instr,
        c_mcol,
        c_mcolid,
        c_emis,
        c_rsc,
        c_suff,
    ) = (
        col("air")?,
        col("replaceable")?,
        col("liquid")?,
        col("ignited_lava")?,
        col("terrain_particles")?,
        col("push")?,
        col("instrument")?,
        col("map_color")?,
        col("map_color_id")?,
        col("emissive")?,
        col("redstone_conductor")?,
        col("suffocating")?,
    );
    let (c_view, c_off, c_sturdy, c_full, c_snd, c_fluid, c_shape, c_coll, c_occl) = (
        col("view_blocking")?,
        col("offset")?,
        col("sturdy")?,
        col("full_collision")?,
        col("sound")?,
        col("fluid")?,
        col("shape")?,
        col("collision")?,
        col("occlusion")?,
    );
    let c_sturdy_center = col("sturdy_center")?;
    let c_sturdy_rigid = col("sturdy_rigid")?;
    let c_coll_faces = col("collision_faces")?;
    let (c_pf_land, c_pf_water) = (col("pf_land")?, col("pf_water")?);

    let states = root["states"]
        .as_array()
        .ok_or_else(|| DataError("blocks.json: missing states".into()))?;
    let shapes = root["shapes"]
        .as_array()
        .ok_or_else(|| DataError("blocks.json: missing shapes".into()))?;

    for (idx, blk) in blocks.iter().enumerate() {
        if i(&blk["id"], "block.id")? as usize != idx {
            return Err(DataError(format!("blocks.json: block id/index mismatch at {idx}")));
        }
    }

    let mut state_block = vec![0u16; states.len()];
    {
        let mut cursor = 0usize;
        let mut ordered: Vec<usize> = (0..blocks.len()).collect();
        ordered.sort_by_key(|&bi| blocks[bi]["state_min"].as_i64().unwrap_or(0));
        for bi in ordered {
            let lo = i(&blocks[bi]["state_min"], "block.state_min")? as usize;
            let hi = i(&blocks[bi]["state_max"], "block.state_max")? as usize;
            for sid in lo..=hi {
                state_block[sid] = bi as u16;
            }
            cursor = hi + 1;
        }
        if cursor != states.len() {
            return Err(DataError("blocks.json: state range coverage mismatch".into()));
        }
    }

    let mut instruments_vec: Vec<String> = states
        .iter()
        .map(|st| s(&st[c_instr], "state.instrument").map(str::to_string))
        .collect::<Result<Vec<_>, _>>()?;
    instruments_vec.sort();
    instruments_vec.dedup();
    let instruments_idx: FxHashMap<&str, u8> = instruments_vec
        .iter()
        .enumerate()
        .map(|(idx, name)| (name.as_str(), idx as u8))
        .collect();
    let instruments: &'static [&'static str] = instruments_vec
        .iter()
        .map(|name| intern.intern(name))
        .collect::<Vec<_>>()
        .leak();

    let mut sound_vec: Vec<String> = states
        .iter()
        .map(|st| s(&st[c_snd], "state.sound").map(str::to_string))
        .collect::<Result<Vec<_>, _>>()?;
    sound_vec.sort();
    sound_vec.dedup();
    let sound_idx: FxHashMap<&str, u8> = sound_vec
        .iter()
        .enumerate()
        .map(|(idx, name)| (name.as_str(), idx as u8))
        .collect();
    let sound_types: &'static [&'static str] = sound_vec
        .iter()
        .map(|name| intern.intern(name))
        .collect::<Vec<_>>()
        .leak();

    // Flattened AABB table + deduplicated shape range indices (u16 per state).
    let mut shape_ranges_vec = Vec::with_capacity(shapes.len());
    let mut shape_flat_vec = Vec::new();
    {
        let mut off = 0u32;
        for shape in shapes {
            let start = off;
            let arr = shape
                .as_array()
                .ok_or_else(|| DataError("blocks.json: shape entry not array".into()))?;
            for a in arr {
                shape_flat_vec.push(Aabb {
                    min_x: a[0].as_f64().unwrap_or(0.0),
                    min_y: a[1].as_f64().unwrap_or(0.0),
                    min_z: a[2].as_f64().unwrap_or(0.0),
                    max_x: a[3].as_f64().unwrap_or(0.0),
                    max_y: a[4].as_f64().unwrap_or(0.0),
                    max_z: a[5].as_f64().unwrap_or(0.0),
                });
                off += 1;
            }
            shape_ranges_vec.push((start, off));
        }
    }

    let collect_shape_indices = |col_idx: usize| -> Result<&'static [u16], DataError> {
        let mut out = Vec::with_capacity(states.len());
        for st in states {
            let idx = st[col_idx]
                .as_u64()
                .ok_or_else(|| DataError("blocks.json: shape idx not u64".into()))?;
            let idx_u16 = u16::try_from(idx)
                .map_err(|_| DataError(format!("blocks.json: shape idx {idx} exceeds u16")))?;
            out.push(idx_u16);
        }
        Ok(out.leak())
    };
    let shape_idx = collect_shape_indices(c_shape)?;
    let collision_idx = collect_shape_indices(c_coll)?;
    let occlusion_idx = collect_shape_indices(c_occl)?;

    let mut physics_unique_vec: Vec<BlockStatePhysics> = Vec::with_capacity(2048);
    let mut physics_dedup: FxHashMap<PhysicsKey, u16> =
        FxHashMap::with_capacity_and_hasher(2048, Default::default());
    let mut state_physics_idx = Vec::with_capacity(states.len());
    for (sid, st) in states.iter().enumerate() {
        let mut fl: u32 = 0;
        for (bit, col_idx) in [
            (0, c_air),
            (1, c_repl),
            (2, c_rt),
            (3, c_occ),
            (4, c_solidr),
            (5, c_sky),
            (6, c_lshape),
            (7, c_solid),
            (8, c_bm),
            (9, c_liq),
            (10, c_lava),
            (11, c_terr),
            (12, c_emis),
            (13, c_rsc),
            (14, c_suff),
            (15, c_view),
            (16, c_off),
            (17, c_full),
        ] {
            if b(&st[col_idx], "state.bool")? {
                fl |= 1 << bit;
            }
        }
        fl |= ((i(&st[c_sturdy_center], "state.sturdy_center")? as u32) & 0x3f) << 24;
        if b(&st[c_pf_land], "state.pf_land")? {
            fl |= 1 << 30;
        }
        if b(&st[c_pf_water], "state.pf_water")? {
            fl |= 1 << 31;
        }
        let fluid = &st[c_fluid];
        let (fluid_type, fluid_amount) = if let Some(fname) = fluid.as_str() {
            (
                *fluid_ids
                    .get(fname)
                    .ok_or_else(|| DataError(format!("unknown fluid name {fname}")))?,
                0i64,
            )
        } else {
            let farr = fluid
                .as_array()
                .ok_or_else(|| DataError("state.fluid not str or array".into()))?;
            let fname = s(&farr[0], "state.fluid[0]")?;
            let amt = i(&farr[1], "state.fluid[1]")?;
            for (bit, fi) in [(20, 2), (21, 3), (22, 4), (23, 5)] {
                if b(&farr[fi], "state.fluid.flag")? {
                    fl |= 1 << bit;
                }
            }
            fl |= 1 << 19;
            (
                *fluid_ids
                    .get(fname)
                    .ok_or_else(|| DataError(format!("unknown fluid name {fname}")))?,
                amt,
            )
        };
        let blk = &blocks[state_block[sid] as usize];
        if b(&blk["has_block_entity"], "block.has_block_entity")? {
            fl |= 1 << 18;
        }
        let push_reaction = match i(&st[c_push], "state.push")? as u8 {
            0 => PushReaction::PushPull,
            1 => PushReaction::Push,
            2 => PushReaction::Popped,
            3 => PushReaction::Immoveable,
            _ => PushReaction::IgnoreEntity,
        };
        let instr_name = s(&st[c_instr], "state.instrument")?;
        let snd_name = s(&st[c_snd], "state.sound")?;
        let blk_name = s(&blk["name"], "block.name")?;

        let (cs, ce) = shape_ranges_vec[collision_idx[sid] as usize];
        let coll_slice = &shape_flat_vec[cs as usize..ce as usize];
        let has_large_collision_shape = coll_slice.iter().any(|b| {
            b.min_x < 0.0
                || b.min_y < 0.0
                || b.min_z < 0.0
                || b.max_x > 1.0
                || b.max_y > 1.0
                || b.max_z > 1.0
        });
        let collision_class = if matches!(
            blk_name,
            "minecraft:moving_piston"
                | "minecraft:scaffolding"
                | "minecraft:powder_snow"
                | "minecraft:lava"
        ) {
            crate::block::CollisionClass::Special
        } else if coll_slice.is_empty() {
            crate::block::CollisionClass::Empty
        } else if coll_slice.len() == 1 && {
            let b = &coll_slice[0];
            b.min_x <= 0.0
                && b.min_y <= 0.0
                && b.min_z <= 0.0
                && b.max_x >= 1.0
                && b.max_y >= 1.0
                && b.max_z >= 1.0
        } {
            crate::block::CollisionClass::FullCube
        } else {
            crate::block::CollisionClass::StaticShape
        };
        let step_on_kind = match blk_name {
            "minecraft:magma_block" => 1,
            "minecraft:redstone_ore"
            | "minecraft:deepslate_redstone_ore"
            | "minecraft:slime_block"
            | "minecraft:turtle_egg"
            | "minecraft:sculk_sensor"
            | "minecraft:calibrated_sculk_sensor"
            | "minecraft:sculk_shrieker" => 2,
            _ => 0,
        };
        let climbable = matches!(
            blk_name,
            "minecraft:ladder"
                | "minecraft:vine"
                | "minecraft:scaffolding"
                | "minecraft:weeping_vines"
                | "minecraft:weeping_vines_plant"
                | "minecraft:twisting_vines"
                | "minecraft:twisting_vines_plant"
                | "minecraft:cave_vines"
                | "minecraft:cave_vines_plant"
        );

        let phys = BlockStatePhysics {
            destroy_speed: f(&st[c_destroy], "state.destroy_speed")?,
            explosion_resistance: f(&st[c_resist], "state.explosion_resistance")?,
            friction: f(&blk["friction"], "block.friction")?,
            speed_factor: f(&blk["speed_factor"], "block.speed_factor")?,
            jump_factor: f(&blk["jump_factor"], "block.jump_factor")?,
            bounce_restitution: f(&blk["bounce_restitution"], "block.bounce_restitution")?,
            light_emission: i(&st[c_light], "state.light")? as u8,
            light_dampening: i(&st[c_damp], "state.light_damp")? as u8,
            map_color: i(&st[c_mcol], "state.map_color")? as u32,
            map_color_id: i(&st[c_mcolid], "state.map_color_id")? as u8,
            can_occlude: fl & 8 != 0,
            solid_render: fl & 16 != 0,
            propagates_skylight_down: fl & 32 != 0,
            use_shape_for_light_occlusion: fl & 64 != 0,
            solid: fl & 128 != 0,
            blocks_motion: fl & 256 != 0,
            is_air: fl & 1 != 0,
            replaceable: fl & 2 != 0,
            randomly_ticking: fl & 4 != 0,
            liquid: fl & 512 != 0,
            ignited_by_lava: fl & 1024 != 0,
            spawn_terrain_particles: fl & 2048 != 0,
            push_reaction,
            instrument: instruments_idx[instr_name],
            sound_type: sound_idx[snd_name],
            emissive_rendering: fl & 4096 != 0,
            is_redstone_conductor: fl & 8192 != 0,
            is_suffocating: fl & 16384 != 0,
            is_view_blocking: fl & 32768 != 0,
            has_offset_function: fl & 65536 != 0,
            is_collision_shape_full_block: fl & 131072 != 0,
            sturdy_faces: i(&st[c_sturdy], "state.sturdy")? as u8,
            sturdy_center_faces: ((fl >> 24) & 0x3f) as u8,
            sturdy_rigid_faces: i(&st[c_sturdy_rigid], "state.sturdy_rigid")? as u8,
            collision_faces: i(&st[c_coll_faces], "state.collision_faces")? as u8,
            has_block_entity: fl & 262144 != 0,
            has_fluid: fl & 524288 != 0,
            fluid_type: fluid_type as u16,
            fluid_amount: fluid_amount as u8,
            fluid_source: fl & 1048576 != 0,
            fluid_falling: fl & 2097152 != 0,
            fluid_randomly_ticking: fl & 4194304 != 0,
            waterlogged: fl & 8388608 != 0,
            pathfindable_land: fl & 0x4000_0000 != 0,
            pathfindable_water: fl & 0x8000_0000 != 0,
            collision_class,
            has_large_collision_shape,
            step_on_kind,
            climbable,
        };
        let key = PhysicsKey::of(&phys, fl);
        let pidx = match physics_dedup.get(&key) {
            Some(&idx) => idx,
            None => {
                let idx = u16::try_from(physics_unique_vec.len())
                    .map_err(|_| DataError("unique BlockStatePhysics count exceeds u16".into()))?;
                physics_unique_vec.push(phys);
                physics_dedup.insert(key, idx);
                idx
            }
        };
        state_physics_idx.push(pidx);
    }

    let mut blocks_by_name: Vec<(&'static str, u16)> = Vec::with_capacity(blocks.len());
    let mut block_records: Vec<BlockRecord> = Vec::with_capacity(blocks.len());

    for (id, blk) in blocks.iter().enumerate() {
        let name = intern.intern(s(&blk["name"], "block.name")?);
        let item = intern.opt(&blk["item"]);
        let keys_arr = blk["property_keys"]
            .as_array()
            .ok_or_else(|| DataError("block.property_keys not array".into()))?;
        let values_arr = blk["property_values"]
            .as_array()
            .ok_or_else(|| DataError("block.property_values not array".into()))?;

        let mut property_values_vec: Vec<&'static [&'static str]> =
            Vec::with_capacity(values_arr.len());
        let mut counts: Vec<usize> = Vec::with_capacity(values_arr.len());
        for vs in values_arr {
            let arr = vs
                .as_array()
                .ok_or_else(|| DataError("block.property_values[i] not array".into()))?;
            let list: Vec<&'static str> = arr
                .iter()
                .map(|v| Ok(intern.intern(s(v, "block.property_value")?)))
                .collect::<Result<Vec<_>, DataError>>()?;
            counts.push(list.len());
            property_values_vec.push(list.leak());
        }
        let mut strides = vec![1u16; counts.len()];
        for idx in (0..counts.len().saturating_sub(1)).rev() {
            strides[idx] = strides[idx + 1] * counts[idx + 1] as u16;
        }
        let property_keys: &'static [&'static str] = keys_arr
            .iter()
            .map(|k| Ok(intern.intern(s(k, "block.property_key")?)))
            .collect::<Result<Vec<_>, DataError>>()?
            .leak();

        let state_min = i(&blk["state_min"], "block.state_min")? as u16;
        let state_max = i(&blk["state_max"], "block.state_max")? as u16;
        let default_state = i(&blk["default_state"], "block.default_state")? as u16;
        let has_block_entity = b(&blk["has_block_entity"], "block.has_block_entity")?;
        let block_entity_type = intern.opt(&blk["block_entity_type"]);
        let reschedules = reschedules_water_on_shape(blk);

        // Verify mixed-radix stride model matches state property list
        if !property_keys.is_empty() {
            for sid in state_min..=state_max {
                let offset = (sid - state_min) as usize;
                let props = states[sid as usize][c_props]
                    .as_array()
                    .ok_or_else(|| DataError("state.props not array".into()))?;
                for (pi, p) in props.iter().enumerate() {
                    let digit = (offset / strides[pi] as usize) % counts[pi];
                    if s(p, "state.prop")? != property_values_vec[pi][digit] {
                        return Err(DataError(format!(
                            "stride model mismatch on {name} state {sid}"
                        )));
                    }
                }
            }
        }

        blocks_by_name.push((name, id as u16));
        block_records.push(BlockRecord {
            id: id as u16,
            name,
            item,
            property_keys,
            property_values: property_values_vec.leak(),
            prop_strides: strides.leak(),
            state_min,
            state_max,
            default_state,
            has_block_entity,
            block_entity_type,
            reschedules_water_on_shape: reschedules,
        });
    }
    blocks_by_name.sort();

    let blocks_by_item: FxHashMap<&'static str, u16> = block_records
        .iter()
        .filter_map(|blk| blk.item.map(|it| (it, blk.id)))
        .collect();

    Ok((
        states.len(),
        blocks.len(),
        instruments,
        sound_types,
        state_block.leak(),
        shape_idx,
        collision_idx,
        occlusion_idx,
        shape_ranges_vec.leak(),
        shape_flat_vec.leak(),
        state_physics_idx.leak(),
        physics_unique_vec.leak(),
        BlockTables {
            blocks: block_records,
            blocks_by_name,
            blocks_by_item,
        },
    ))
}

fn load_items(
    root: &Value,
    intern: &mut Interner,
) -> Result<(usize, ItemTables, Vec<Option<&'static str>>), DataError> {
    let items_arr = root["items"]
        .as_array()
        .ok_or_else(|| DataError("items.json: missing items array".into()))?;
    let mut items = Vec::with_capacity(items_arr.len());
    let mut by_name = Vec::with_capacity(items_arr.len());
    let mut components = Vec::with_capacity(items_arr.len());
    for (idx, it) in items_arr.iter().enumerate() {
        if i(&it["id"], "item.id")? as usize != idx {
            return Err(DataError(format!("items.json: id/index mismatch at {idx}")));
        }
        let name = intern.intern(s(&it["name"], "item.name")?);
        let max_stack_size = i(&it["max_stack_size"], "item.max_stack_size")? as u16;
        items.push(ItemRecord {
            id: idx as u16,
            name,
            max_stack_size,
        });
        by_name.push((name, idx as u16));
        components.push(intern.opt(&it["components"]));
    }
    by_name.sort();
    Ok((
        items_arr.len(),
        ItemTables {
            items,
            by_name: by_name.leak(),
        },
        components,
    ))
}

fn load_entities(
    root: &Value,
    intern: &mut Interner,
) -> Result<(usize, EntityTables), DataError> {
    let arr = root["entities"]
        .as_array()
        .ok_or_else(|| DataError("entities.json: missing entities array".into()))?;
    let mut entities = Vec::with_capacity(arr.len());
    let mut by_name = Vec::with_capacity(arr.len());
    for (idx, e) in arr.iter().enumerate() {
        if i(&e["id"], "entity.id")? as usize != idx {
            return Err(DataError(format!("entities.json: id/index mismatch at {idx}")));
        }
        let name = intern.intern(s(&e["name"], "entity.name")?);
        entities.push(EntityTypeRecord {
            id: idx as u16,
            name,
            width: f(&e["width"], "entity.width")?,
            height: f(&e["height"], "entity.height")?,
            eye_height: f(&e["eye_height"], "entity.eye_height")?,
            category: intern.intern(s(&e["category"], "entity.category")?),
            client_tracking_range: i(&e["client_tracking_range"], "entity.ctr")? as u8,
            update_interval: i(&e["update_interval"], "entity.update_interval")? as u32,
            can_summon: b(&e["can_summon"], "entity.can_summon")?,
            can_serialize: b(&e["can_serialize"], "entity.can_serialize")?,
            fire_immune: b(&e["fire_immune"], "entity.fire_immune")?,
            can_spawn_far_from_player: b(&e["can_spawn_far_from_player"], "entity.csffp")?,
            allowed_in_peaceful: b(&e["peaceful"], "entity.peaceful")?,
            track_deltas: b(&e["track_deltas"], "entity.track_deltas")?,
            vanilla_features: b(&e["vanilla_features"], "entity.vanilla_features")?,
            loot_table: intern.opt(&e["loot_table"]),
        });
        by_name.push((name, idx as u16));
    }
    by_name.sort();
    Ok((
        arr.len(),
        EntityTables {
            entities,
            by_name: by_name.leak(),
        },
    ))
}

fn load_entity_data(root: &Value, intern: &mut Interner) -> Result<EntityDataTables, DataError> {
    let accessors = root["accessors"]
        .as_object()
        .ok_or_else(|| DataError("entity_data.json: missing accessors".into()))?;
    let types = root["types"]
        .as_object()
        .ok_or_else(|| DataError("entity_data.json: missing types".into()))?;

    let mut layouts = FxHashMap::default();
    let mut classes = FxHashMap::default();
    let mut mobs = FxHashSet::default();

    for (name, chain_val) in types {
        let key = intern.intern(&format!("minecraft:{name}"));
        let chain = chain_val
            .as_array()
            .ok_or_else(|| DataError(format!("entity_data.json: {name} chain not array")))?;

        let mut pairs: BTreeMap<u8, u8> = BTreeMap::new();
        let mut class_list: Vec<&'static str> = Vec::with_capacity(chain.len());
        let mut is_mob = false;
        for cls_v in chain {
            let cls_name = s(cls_v, "entity_data.chain")?;
            if cls_name == "net.minecraft.world.entity.Mob" {
                is_mob = true;
            }
            class_list.push(intern.intern(cls_name));
            let recs = accessors
                .get(cls_name)
                .and_then(Value::as_array)
                .ok_or_else(|| DataError(format!("entity_data.json: missing accessors for {cls_name}")))?;
            for rec in recs {
                let id = u8::try_from(i(&rec["id"], "accessor.id")?)
                    .map_err(|_| DataError("accessor id out of u8 range".into()))?;
                let ser = u8::try_from(i(&rec["serializer"], "accessor.serializer")?)
                    .map_err(|_| DataError("serializer id out of u8 range".into()))?;
                if pairs.insert(id, ser).is_some() {
                    return Err(DataError(format!(
                        "{name}: duplicate accessor id {id} in class chain"
                    )));
                }
            }
        }
        let layout_slice: &'static [(u8, u8)] = pairs.into_iter().collect::<Vec<_>>().leak();
        layouts.insert(key, layout_slice);
        classes.insert(key, &*class_list.leak());
        if is_mob {
            mobs.insert(key);
        }
    }

    Ok(EntityDataTables {
        layouts,
        classes,
        mobs,
    })
}

fn load_registries(root: &Value, intern: &mut Interner) -> Result<Vec<RegistryTable>, DataError> {
    let obj = root
        .as_object()
        .ok_or_else(|| DataError("registries.json: expected object".into()))?;
    let mut names: Vec<&String> = obj.keys().collect();
    names.sort();

    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let reg = &obj[name];
        let entries = reg["entries"]
            .as_object()
            .ok_or_else(|| DataError(format!("registries.json: {name} missing entries")))?;
        let n = entries.len();
        let mut by_id: Vec<&'static str> = vec![""; n];
        let mut by_name: Vec<(&'static str, i32)> = Vec::with_capacity(n);
        for (en, ev) in entries {
            let id = i(&ev["protocol_id"], "registry.protocol_id")?;
            if !(0..n as i64).contains(&id) {
                return Err(DataError(format!("{name}/{en}: id {id} out of range 0..{n}")));
            }
            let interned_en = intern.intern(en);
            by_id[id as usize] = interned_en;
            by_name.push((interned_en, id as i32));
        }
        by_name.sort();
        out.push(RegistryTable {
            name: intern.intern(name),
            entries_by_id: by_id.leak(),
            entries_by_name: by_name.leak(),
            default: intern.opt(&reg["default"]),
        });
    }
    Ok(out)
}

#[allow(clippy::type_complexity)]
fn load_synced(
    root: &Value,
    intern: &mut Interner,
) -> Result<
    (
        Vec<(&'static str, &'static [&'static str])>,
        Vec<SyncedRegistry>,
        Vec<SyncedLookup>,
    ),
    DataError,
> {
    let regs = root["registries"]
        .as_array()
        .ok_or_else(|| DataError("synced_registries.json: missing registries".into()))?;

    let mut synced_registries = Vec::with_capacity(regs.len());
    let mut synced_all = Vec::with_capacity(regs.len());

    for r in regs {
        let rname = intern.intern(s(&r["name"], "synced.name")?);
        let ents = r["entries"]
            .as_array()
            .ok_or_else(|| DataError("synced.entries not array".into()))?;
        let mut entry_names = Vec::with_capacity(ents.len());
        let mut entry_data = Vec::with_capacity(ents.len());
        for e in ents {
            entry_names.push(intern.intern(s(&e["name"], "synced.entry.name")?));
            entry_data.push(intern.intern(s(&e["data"], "synced.entry.data")?));
        }
        let entries_slice: &'static [&'static str] = entry_names.leak();
        let data_slice: &'static [&'static str] = entry_data.leak();
        synced_registries.push((rname, entries_slice));
        synced_all.push(SyncedRegistry {
            name: rname,
            entries: entries_slice,
            data: data_slice,
        });
    }

    let mut by_reg: Vec<&Value> = regs.iter().collect();
    by_reg.sort_by_key(|r| r["name"].as_str().unwrap_or(""));
    let mut synced_by_name = Vec::with_capacity(by_reg.len());
    for r in by_reg {
        let rname = intern.intern(s(&r["name"], "synced.name")?);
        let ents = r["entries"].as_array().unwrap();
        let mut pairs: Vec<(&'static str, u16)> = ents
            .iter()
            .enumerate()
            .map(|(idx, e)| Ok((intern.intern(s(&e["name"], "synced.entry.name")?), idx as u16)))
            .collect::<Result<Vec<_>, DataError>>()?;
        pairs.sort();
        synced_by_name.push(SyncedLookup {
            name: rname,
            entries_by_name: pairs.leak(),
        });
    }

    Ok((synced_registries, synced_all, synced_by_name))
}

fn load_tags(
    root: &Value,
    intern: &mut Interner,
) -> Result<(Vec<TagRegistry>, Vec<SortedTagRegistry>), DataError> {
    let obj = root
        .as_object()
        .ok_or_else(|| DataError("tags.json: expected object".into()))?;
    let mut reg_names: Vec<&String> = obj.keys().collect();
    reg_names.sort();

    let mut tags_all = Vec::with_capacity(reg_names.len());
    let mut tags_sorted = Vec::with_capacity(reg_names.len());

    for rn in reg_names {
        let rname = intern.intern(rn);
        let tag_map = obj[rn]
            .as_object()
            .ok_or_else(|| DataError(format!("tags.json: {rn} not object")))?;
        let mut tag_names: Vec<&String> = tag_map.keys().collect();
        tag_names.sort();

        let mut all_list: Vec<(&'static str, &'static [i32])> = Vec::with_capacity(tag_names.len());
        let mut sorted_list: Vec<(&'static str, &'static [u16])> =
            Vec::with_capacity(tag_names.len());
        for tn in tag_names {
            let tname = intern.intern(tn);
            let ids_arr = tag_map[tn]
                .as_array()
                .ok_or_else(|| DataError(format!("tags.json: {rn}/{tn} not array")))?;
            let i32s: Vec<i32> = ids_arr
                .iter()
                .map(|v| Ok(i(v, "tag.id")? as i32))
                .collect::<Result<Vec<_>, DataError>>()?;
            let mut u16s: Vec<u16> = i32s.iter().map(|&x| x as u16).collect();
            u16s.sort();
            all_list.push((tname, i32s.leak()));
            sorted_list.push((tname, u16s.leak()));
        }
        tags_all.push(TagRegistry {
            name: rname,
            tags: all_list.leak(),
        });
        tags_sorted.push(SortedTagRegistry {
            name: rname,
            tags: sorted_list.leak(),
        });
    }

    Ok((tags_all, tags_sorted))
}

fn collect_json_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), DataError> {
    let entries = fs::read_dir(dir)
        .map_err(|e| DataError(format!("reading {}: {e}", dir.display())))?;
    for entry in entries {
        let p = entry
            .map_err(|e| DataError(format!("dir entry in {}: {e}", dir.display())))?
            .path();
        if p.is_dir() {
            collect_json_files(&p, out)?;
        } else if p.extension().and_then(|e| e.to_str()) == Some("json") {
            out.push(p);
        }
    }
    Ok(())
}

fn load_block_transformers(
    base_dir: &Path,
    intern: &mut Interner,
) -> Result<Vec<(&'static str, &'static str)>, DataError> {
    let dir = resolve_data_file(base_dir, "block_transformer")?;
    let mut files = Vec::new();
    collect_json_files(&dir, &mut files)?;
    files.sort();
    let mut entries = Vec::with_capacity(files.len());
    for path in files {
        let stem = path
            .file_stem()
            .ok_or_else(|| DataError(format!("{}: no file stem", path.display())))?
            .to_string_lossy()
            .to_string();
        let text = fs::read_to_string(&path)
            .map_err(|e| DataError(format!("reading {}: {e}", path.display())))?;
        let v: Value = serde_json::from_str(&text)
            .map_err(|e| DataError(format!("parsing {}: {e}", path.display())))?;
        let min = serde_json::to_string(&v)
            .map_err(|e| DataError(format!("serializing {}: {e}", path.display())))?;
        entries.push((intern.intern(&format!("minecraft:{stem}")), intern.intern(&min)));
    }
    let order = ["minecraft:axe", "minecraft:hoe", "minecraft:honeycomb", "minecraft:shovel"];
    entries.sort_by_key(|(name, _)| order.iter().position(|o| o == name).unwrap_or(usize::MAX));
    if entries.len() != order.len() {
        return Err(DataError(
            "expected the four vanilla block_transformer entries (axe, hoe, honeycomb, shovel)".into(),
        ));
    }
    Ok(entries)
}
