//! Zero-copy `memmap2` read-only binary cache for `mc-data` (`beichen-data.bin`, DM4).
//!
//! On the first boot against an extracted `vanilla-data/` directory, `DataStore::load`
//! parses the JSON files one at a time and atomically writes `beichen-data.bin`.
//! Subsequent boots map `beichen-data.bin` read-only (`MAP_SHARED`), validate its
//! version/file fingerprint, and point every `&'static str` in `DataStore` directly
//! into the OS-shared read-only mmap with zero JSON parsing and zero per-string
//! heap allocations. If `vanilla-data/` is read-only or the cache is stale/corrupt,
//! loading falls back transparently to the streaming JSON loader.

use std::fs;
#[cfg(not(target_arch = "wasm32"))]
use std::fs::File;
#[cfg(not(target_arch = "wasm32"))]
use std::io::Write;
use std::path::Path;
use std::time::UNIX_EPOCH;

#[cfg(not(target_arch = "wasm32"))]
use memmap2::Mmap;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::blob::{
    BlockTables, DataStore, DatapackIdTables, EntityDataTables, EntityTables, ItemTables,
};
use crate::block::{BlockRecord, BlockStatePhysics, CollisionClass, PushReaction};
use crate::entity::EntityTypeRecord;
use crate::item::ItemRecord;
use crate::math::Aabb;
use crate::registry::RegistryTable;
use crate::runtime::resolve_data_file;
use crate::synced::{SyncedLookup, SyncedRegistry};
use crate::tags::{SortedTagRegistry, TagRegistry};

const MAGIC: [u8; 8] = *b"BCDATA01";
const CACHE_FILE: &str = "beichen-data.bin";
const SCHEMA_VERSION: u32 = 2;

const FINGERPRINT_FILES: &[&str] = &[
    "blocks.json",
    "items.json",
    "entities.json",
    "entity_data.json",
    "registries.json",
    "synced_registries.json",
    "tags.json",
    "command_roots.txt",
    "datapack_ids/loot_table.txt",
    "datapack_ids/predicate.txt",
    "datapack_ids/recipe.txt",
    "datapack_ids/dialog.txt",
    "datapack_ids/worldgen_feature.txt",
    "datapack_ids/worldgen_template_pool.txt",
    "block_transformer/axe.json",
    "block_transformer/hoe.json",
    "block_transformer/honeycomb.json",
    "block_transformer/shovel.json",
];

fn fnv1a_feed(state: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *state ^= b as u64;
        *state = state.wrapping_mul(0x0000_0100_0000_01B3);
    }
}

/// Fast, deterministic 256-bit fingerprint of `vanilla-data` source metadata +
/// game/protocol/cache schema versions.
pub(crate) fn compute_fingerprint(base_dir: &Path) -> [u8; 32] {
    let mut h0: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h1: u64 = 0x8422_2325_cbf2_9ce4;
    let mut h2: u64 = 0x1000_0000_01b3_1337;
    let mut h3: u64 = 0x9e37_79b9_7f4a_7c15;

    let mut feed = |bytes: &[u8]| {
        fnv1a_feed(&mut h0, bytes);
        fnv1a_feed(&mut h1, bytes);
        h1 = h1.rotate_left(7);
        fnv1a_feed(&mut h2, bytes);
        h2 = h2.rotate_right(13);
        fnv1a_feed(&mut h3, bytes);
        h3 = h3.wrapping_add(0x9e37_79b9_7f4a_7c15);
    };

    feed(crate::GAME_VERSION.as_bytes());
    feed(&crate::PROTOCOL_VERSION.to_le_bytes());
    feed(&SCHEMA_VERSION.to_le_bytes());
    feed(&[cfg!(target_endian = "little") as u8]);

    for &rel in FINGERPRINT_FILES {
        feed(rel.as_bytes());
        if let Ok(path) = resolve_data_file(base_dir, rel)
            && let Ok(meta) = fs::metadata(&path)
        {
            feed(&meta.len().to_le_bytes());
            if let Ok(modified) = meta.modified()
                && let Ok(dur) = modified.duration_since(UNIX_EPOCH)
            {
                feed(&dur.as_secs().to_le_bytes());
                feed(&dur.subsec_nanos().to_le_bytes());
            }
        }
    }

    let mut out = [0u8; 32];
    out[0..8].copy_from_slice(&h0.to_le_bytes());
    out[8..16].copy_from_slice(&h1.to_le_bytes());
    out[16..24].copy_from_slice(&h2.to_le_bytes());
    out[24..32].copy_from_slice(&h3.to_le_bytes());
    out
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(unsafe_code)]
fn map_readonly(file: &File) -> std::io::Result<Mmap> {
    // SAFETY: `beichen-data.bin` is written atomically via temp-file + rename and
    // is never mutated in place while mapped. The returned `Mmap` is read-only
    // (`MAP_SHARED`) and lives for `'static` once validated.
    let mmap = unsafe { Mmap::map(file) }?;
    #[cfg(unix)]
    {
        // Random-access lookup tables (blocks/items/registries/tags): disable
        // sequential kernel readahead so cold pages stay paged out of RssFile.
        let _ = mmap.advise(memmap2::Advice::Random);
    }
    Ok(mmap)
}

/// Decode a validated `beichen-data.bin` owned byte buffer into [`DataStore`].
///
/// Used directly on `wasm32` (WASI preopen has no `mmap`) and unit-tested on
/// host targets for exact parity with the `MAP_SHARED` mmap path. Validates
/// magic, fingerprint, bounds, and UTF-8 before leaking `bytes` once for `'static`.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn try_load_from_bytes(base_dir: &Path, bytes: Box<[u8]>) -> Option<DataStore> {
    if bytes.len() < 48 || bytes[0..8] != MAGIC {
        return None;
    }
    let expected_fp = compute_fingerprint(base_dir);
    if bytes[8..40] != expected_fp {
        return None;
    }
    let pool_len = u64::from_le_bytes(bytes[40..48].try_into().ok()?) as usize;
    let pool_end = 48usize.checked_add(pool_len)?;
    if pool_end > bytes.len() {
        return None;
    }
    // Validate UTF-8 before leaking so a corrupt/stale cache never leaks.
    std::str::from_utf8(&bytes[48..pool_end]).ok()?;

    let static_bytes: &'static [u8] = Box::leak(bytes);
    let pool: &'static str = std::str::from_utf8(&static_bytes[48..pool_end]).ok()?;
    let mut cursor = &static_bytes[pool_end..];
    decode_store(pool, &mut cursor).ok()
}

/// Attempt to load [`DataStore`] from `base_dir/beichen-data.bin` using a
/// read-only `MAP_SHARED` mmap. Returns `None` if missing, stale, or invalid.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn try_load(base_dir: &Path) -> Option<DataStore> {
    let path = base_dir.join(CACHE_FILE);
    let file = File::open(&path).ok()?;
    let mmap = map_readonly(&file).ok()?;
    let bytes: &[u8] = &mmap;
    if bytes.len() < 48 || bytes[0..8] != MAGIC {
        return None;
    }
    let expected_fp = compute_fingerprint(base_dir);
    if bytes[8..40] != expected_fp {
        return None;
    }
    let pool_len = u64::from_le_bytes(bytes[40..48].try_into().ok()?) as usize;
    let pool_end = 48usize.checked_add(pool_len)?;
    if pool_end > bytes.len() {
        return None;
    }
    // Validate UTF-8 before leaking the mmap so a corrupt cache never leaks.
    std::str::from_utf8(&bytes[48..pool_end]).ok()?;

    // Leak the read-only mmap for `'static` lifetime so every `&'static str`
    // in `DataStore` points directly into the OS-shared page cache.
    let static_mmap: &'static Mmap = Box::leak(Box::new(mmap));
    let static_bytes: &'static [u8] = &static_mmap[..];
    let pool: &'static str = std::str::from_utf8(&static_bytes[48..pool_end]).ok()?;
    let mut cursor = &static_bytes[pool_end..];
    decode_store(pool, &mut cursor).ok()
}

/// Attempt to load [`DataStore`] from `base_dir/beichen-data.bin` on `wasm32`
/// by reading the pre-built cache file once into an owned `Box<[u8]>`, avoiding
/// slow multi-MB JSON parsing inside WASI guests.
#[cfg(target_arch = "wasm32")]
pub(crate) fn try_load(base_dir: &Path) -> Option<DataStore> {
    let path = base_dir.join(CACHE_FILE);
    let bytes = fs::read(&path).ok()?.into_boxed_slice();
    try_load_from_bytes(base_dir, bytes)
}

/// Best-effort atomic write of `base_dir/beichen-data.bin`. Silently ignored if
/// `base_dir` is read-only or another process is racing on the same path.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn try_write(base_dir: &Path, store: &DataStore) {
    let target = base_dir.join(CACHE_FILE);
    let tmp = base_dir.join(format!("{CACHE_FILE}.tmp.{}", std::process::id()));
    let fp = compute_fingerprint(base_dir);

    let mut pool = StringPoolBuilder::default();
    let mut payload = Vec::with_capacity(256 * 1024);
    encode_store(store, &mut pool, &mut payload);

    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(&MAGIC)?;
        f.write_all(&fp)?;
        f.write_all(&(pool.buf.len() as u64).to_le_bytes())?;
        f.write_all(&pool.buf)?;
        f.write_all(&payload)?;
        f.flush()?;
        Ok(())
    })();

    if write_res.is_ok() {
        if fs::rename(&tmp, &target).is_err() {
            let _ = fs::remove_file(&tmp);
        }
    } else {
        let _ = fs::remove_file(&tmp);
    }
}

/// No-op on `wasm32`: `/vanilla-data` is mounted strictly read-only inside WASI
/// guests, so skip allocating multi-MB encode buffers that would fail on write.
#[cfg(target_arch = "wasm32")]
pub(crate) fn try_write(_base_dir: &Path, _store: &DataStore) {}

// ---------------------------------------------------------------------------
// String pool & primitive codecs
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct StringPoolBuilder {
    buf: Vec<u8>,
    index: FxHashMap<String, (u32, u32)>,
}

#[cfg(not(target_arch = "wasm32"))]
impl StringPoolBuilder {
    fn intern(&mut self, s: &str) -> (u32, u32) {
        if let Some(&span) = self.index.get(s) {
            return span;
        }
        let off = self.buf.len() as u32;
        let len = s.len() as u32;
        self.buf.extend_from_slice(s.as_bytes());
        self.index.insert(s.to_owned(), (off, len));
        (off, len)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn w_u8(out: &mut Vec<u8>, v: u8) {
    out.push(v);
}
#[cfg(not(target_arch = "wasm32"))]
fn w_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}
#[cfg(not(target_arch = "wasm32"))]
fn w_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
#[cfg(not(target_arch = "wasm32"))]
fn w_i32(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_le_bytes());
}
#[cfg(not(target_arch = "wasm32"))]
fn w_f32(out: &mut Vec<u8>, v: f32) {
    out.extend_from_slice(&v.to_le_bytes());
}
#[cfg(not(target_arch = "wasm32"))]
fn w_f64(out: &mut Vec<u8>, v: f64) {
    out.extend_from_slice(&v.to_le_bytes());
}
#[cfg(not(target_arch = "wasm32"))]
fn w_str(out: &mut Vec<u8>, pool: &mut StringPoolBuilder, s: &str) {
    let (off, len) = pool.intern(s);
    w_u32(out, off);
    w_u32(out, len);
}
#[cfg(not(target_arch = "wasm32"))]
fn w_opt_str(out: &mut Vec<u8>, pool: &mut StringPoolBuilder, s: Option<&str>) {
    match s {
        None => w_u8(out, 0),
        Some(v) => {
            w_u8(out, 1);
            w_str(out, pool, v);
        }
    }
}
#[cfg(not(target_arch = "wasm32"))]
fn w_str_slice(out: &mut Vec<u8>, pool: &mut StringPoolBuilder, slice: &[&str]) {
    w_u32(out, slice.len() as u32);
    for &s in slice {
        w_str(out, pool, s);
    }
}

fn take<'a>(inp: &mut &'a [u8], n: usize) -> Result<&'a [u8], ()> {
    if inp.len() < n {
        return Err(());
    }
    let (head, tail) = inp.split_at(n);
    *inp = tail;
    Ok(head)
}
fn r_u8(inp: &mut &[u8]) -> Result<u8, ()> {
    Ok(take(inp, 1)?[0])
}
fn r_u16(inp: &mut &[u8]) -> Result<u16, ()> {
    Ok(u16::from_le_bytes(take(inp, 2)?.try_into().unwrap()))
}
fn r_u32(inp: &mut &[u8]) -> Result<u32, ()> {
    Ok(u32::from_le_bytes(take(inp, 4)?.try_into().unwrap()))
}
fn r_i32(inp: &mut &[u8]) -> Result<i32, ()> {
    Ok(i32::from_le_bytes(take(inp, 4)?.try_into().unwrap()))
}
fn r_f32(inp: &mut &[u8]) -> Result<f32, ()> {
    Ok(f32::from_le_bytes(take(inp, 4)?.try_into().unwrap()))
}
fn r_f64(inp: &mut &[u8]) -> Result<f64, ()> {
    Ok(f64::from_le_bytes(take(inp, 8)?.try_into().unwrap()))
}
fn r_str(pool: &'static str, inp: &mut &[u8]) -> Result<&'static str, ()> {
    let off = r_u32(inp)? as usize;
    let len = r_u32(inp)? as usize;
    let end = off.checked_add(len).ok_or(())?;
    pool.get(off..end).ok_or(())
}
fn r_opt_str(pool: &'static str, inp: &mut &[u8]) -> Result<Option<&'static str>, ()> {
    match r_u8(inp)? {
        0 => Ok(None),
        1 => Ok(Some(r_str(pool, inp)?)),
        _ => Err(()),
    }
}
fn r_str_slice(pool: &'static str, inp: &mut &[u8]) -> Result<&'static [&'static str], ()> {
    let n = r_u32(inp)? as usize;
    let mut v = Vec::with_capacity(n);
    for _ in 0..n {
        v.push(r_str(pool, inp)?);
    }
    Ok(v.leak())
}

// ---------------------------------------------------------------------------
// Store encode / decode
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
fn encode_physics(p: &BlockStatePhysics, out: &mut Vec<u8>) {
    w_f32(out, p.destroy_speed);
    w_f32(out, p.explosion_resistance);
    w_f32(out, p.friction);
    w_f32(out, p.speed_factor);
    w_f32(out, p.jump_factor);
    w_f32(out, p.bounce_restitution);
    w_u8(out, p.light_emission);
    w_u8(out, p.light_dampening);
    w_u32(out, p.map_color);
    w_u8(out, p.map_color_id);
    w_u8(out, p.push_reaction as u8);
    w_u8(out, p.instrument);
    w_u8(out, p.sound_type);
    w_u8(out, p.sturdy_faces);
    w_u8(out, p.sturdy_center_faces);
    w_u8(out, p.sturdy_rigid_faces);
    w_u8(out, p.collision_faces);
    w_u16(out, p.fluid_type);
    w_u8(out, p.fluid_amount);
    let mut bits = 0u32;
    let flags = [
        p.can_occlude,
        p.solid_render,
        p.propagates_skylight_down,
        p.use_shape_for_light_occlusion,
        p.solid,
        p.blocks_motion,
        p.is_air,
        p.replaceable,
        p.randomly_ticking,
        p.liquid,
        p.ignited_by_lava,
        p.spawn_terrain_particles,
        p.emissive_rendering,
        p.is_redstone_conductor,
        p.is_suffocating,
        p.is_view_blocking,
        p.has_offset_function,
        p.is_collision_shape_full_block,
        p.has_block_entity,
        p.has_fluid,
        p.fluid_source,
        p.fluid_falling,
        p.fluid_randomly_ticking,
        p.waterlogged,
        p.pathfindable_land,
        p.pathfindable_water,
        p.has_large_collision_shape,
        p.climbable,
    ];
    for (i, f) in flags.into_iter().enumerate() {
        if f {
            bits |= 1 << i;
        }
    }
    w_u32(out, bits);
    w_u8(out, p.collision_class as u8);
    w_u8(out, p.step_on_kind);
}

fn decode_physics(inp: &mut &[u8]) -> Result<BlockStatePhysics, ()> {
    let destroy_speed = r_f32(inp)?;
    let explosion_resistance = r_f32(inp)?;
    let friction = r_f32(inp)?;
    let speed_factor = r_f32(inp)?;
    let jump_factor = r_f32(inp)?;
    let bounce_restitution = r_f32(inp)?;
    let light_emission = r_u8(inp)?;
    let light_dampening = r_u8(inp)?;
    let map_color = r_u32(inp)?;
    let map_color_id = r_u8(inp)?;
    let push_reaction = match r_u8(inp)? {
        0 => PushReaction::PushPull,
        1 => PushReaction::Push,
        2 => PushReaction::Popped,
        3 => PushReaction::Immoveable,
        _ => PushReaction::IgnoreEntity,
    };
    let instrument = r_u8(inp)?;
    let sound_type = r_u8(inp)?;
    let sturdy_faces = r_u8(inp)?;
    let sturdy_center_faces = r_u8(inp)?;
    let sturdy_rigid_faces = r_u8(inp)?;
    let collision_faces = r_u8(inp)?;
    let fluid_type = r_u16(inp)?;
    let fluid_amount = r_u8(inp)?;
    let bits = r_u32(inp)?;
    let collision_class = match r_u8(inp)? {
        0 => CollisionClass::Empty,
        1 => CollisionClass::FullCube,
        2 => CollisionClass::StaticShape,
        _ => CollisionClass::Special,
    };
    let step_on_kind = r_u8(inp)?;
    let b = |i: u32| (bits & (1 << i)) != 0;
    Ok(BlockStatePhysics {
        destroy_speed,
        explosion_resistance,
        friction,
        speed_factor,
        jump_factor,
        bounce_restitution,
        light_emission,
        light_dampening,
        map_color,
        map_color_id,
        can_occlude: b(0),
        solid_render: b(1),
        propagates_skylight_down: b(2),
        use_shape_for_light_occlusion: b(3),
        solid: b(4),
        blocks_motion: b(5),
        is_air: b(6),
        replaceable: b(7),
        randomly_ticking: b(8),
        liquid: b(9),
        ignited_by_lava: b(10),
        spawn_terrain_particles: b(11),
        push_reaction,
        instrument,
        sound_type,
        emissive_rendering: b(12),
        is_redstone_conductor: b(13),
        is_suffocating: b(14),
        is_view_blocking: b(15),
        has_offset_function: b(16),
        is_collision_shape_full_block: b(17),
        sturdy_faces,
        sturdy_center_faces,
        sturdy_rigid_faces,
        collision_faces,
        has_block_entity: b(18),
        has_fluid: b(19),
        fluid_type,
        fluid_amount,
        fluid_source: b(20),
        fluid_falling: b(21),
        fluid_randomly_ticking: b(22),
        waterlogged: b(23),
        pathfindable_land: b(24),
        pathfindable_water: b(25),
        collision_class,
        has_large_collision_shape: b(26),
        step_on_kind,
        climbable: b(27),
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn encode_store(store: &DataStore, pool: &mut StringPoolBuilder, out: &mut Vec<u8>) {
    w_u32(out, store.state_count as u32);
    w_u32(out, store.block_count as u32);
    w_u32(out, store.item_count as u32);
    w_u32(out, store.entity_count as u32);

    w_str_slice(out, pool, store.instruments);
    w_str_slice(out, pool, store.sound_types);

    // State-indexed u16 tables.
    for slice in [
        store.state_block,
        store.state_physics_idx,
        store.shape_idx,
        store.collision_idx,
        store.occlusion_idx,
    ] {
        w_u32(out, slice.len() as u32);
        for &v in slice {
            w_u16(out, v);
        }
    }

    // Shape ranges & flat AABBs.
    w_u32(out, store.shape_ranges.len() as u32);
    for &(s, e) in store.shape_ranges {
        w_u32(out, s);
        w_u32(out, e);
    }
    w_u32(out, store.shape_flat.len() as u32);
    for a in store.shape_flat {
        w_f64(out, a.min_x);
        w_f64(out, a.min_y);
        w_f64(out, a.min_z);
        w_f64(out, a.max_x);
        w_f64(out, a.max_y);
        w_f64(out, a.max_z);
    }

    // Deduplicated physics.
    w_u32(out, store.physics_unique.len() as u32);
    for p in store.physics_unique {
        encode_physics(p, out);
    }

    // Blocks.
    w_u32(out, store.block_tables.blocks.len() as u32);
    for blk in &store.block_tables.blocks {
        w_u16(out, blk.id);
        w_str(out, pool, blk.name);
        w_opt_str(out, pool, blk.item);
        w_str_slice(out, pool, blk.property_keys);
        w_u32(out, blk.property_values.len() as u32);
        for &vals in blk.property_values {
            w_str_slice(out, pool, vals);
        }
        w_u32(out, blk.prop_strides.len() as u32);
        for &st in blk.prop_strides {
            w_u16(out, st);
        }
        w_u16(out, blk.state_min);
        w_u16(out, blk.state_max);
        w_u16(out, blk.default_state);
        w_u8(out, blk.has_block_entity as u8);
        w_opt_str(out, pool, blk.block_entity_type);
        w_u8(out, blk.reschedules_water_on_shape as u8);
    }

    // Items.
    w_u32(out, store.item_tables.items.len() as u32);
    for it in &store.item_tables.items {
        w_u16(out, it.id);
        w_str(out, pool, it.name);
        w_u16(out, it.max_stack_size);
    }
    w_u32(out, store.item_components.len() as u32);
    for &c in &store.item_components {
        w_opt_str(out, pool, c);
    }

    // Entities.
    w_u32(out, store.entity_tables.entities.len() as u32);
    for e in &store.entity_tables.entities {
        w_u16(out, e.id);
        w_str(out, pool, e.name);
        w_f32(out, e.width);
        w_f32(out, e.height);
        w_f32(out, e.eye_height);
        w_str(out, pool, e.category);
        w_u8(out, e.client_tracking_range);
        w_u32(out, e.update_interval);
        let flags = (e.can_summon as u8)
            | ((e.can_serialize as u8) << 1)
            | ((e.fire_immune as u8) << 2)
            | ((e.can_spawn_far_from_player as u8) << 3)
            | ((e.allowed_in_peaceful as u8) << 4)
            | ((e.track_deltas as u8) << 5)
            | ((e.vanilla_features as u8) << 6);
        w_u8(out, flags);
        w_opt_str(out, pool, e.loot_table);
    }

    // EntityDataTables.
    w_u32(out, store.entity_data.layouts.len() as u32);
    for (&k, &pairs) in &store.entity_data.layouts {
        w_str(out, pool, k);
        w_u32(out, pairs.len() as u32);
        for &(id, ser) in pairs {
            w_u8(out, id);
            w_u8(out, ser);
        }
    }
    w_u32(out, store.entity_data.classes.len() as u32);
    for (&k, &cls) in &store.entity_data.classes {
        w_str(out, pool, k);
        w_str_slice(out, pool, cls);
    }
    w_u32(out, store.entity_data.mobs.len() as u32);
    for &m in &store.entity_data.mobs {
        w_str(out, pool, m);
    }

    // Registries.
    w_u32(out, store.registries.len() as u32);
    for r in &store.registries {
        w_str(out, pool, r.name);
        w_str_slice(out, pool, r.entries_by_id);
        w_opt_str(out, pool, r.default);
    }

    // Synced registries.
    w_u32(out, store.synced_all.len() as u32);
    for s in &store.synced_all {
        w_str(out, pool, s.name);
        w_str_slice(out, pool, s.entries);
        w_str_slice(out, pool, s.data);
    }

    // Tags.
    w_u32(out, store.tags_all.len() as u32);
    for tr in &store.tags_all {
        w_str(out, pool, tr.name);
        w_u32(out, tr.tags.len() as u32);
        for &(tn, ids) in tr.tags {
            w_str(out, pool, tn);
            w_u32(out, ids.len() as u32);
            for &id in ids {
                w_i32(out, id);
            }
        }
    }

    // Block transformers.
    w_u32(out, store.block_transformer_json.len() as u32);
    for &(name, json) in &store.block_transformer_json {
        w_str(out, pool, name);
        w_str(out, pool, json);
    }

    // Command roots & datapack IDs.
    w_str_slice(out, pool, store.command_roots);
    w_str_slice(out, pool, store.datapack_ids.loot_table);
    w_str_slice(out, pool, store.datapack_ids.predicate);
    w_str_slice(out, pool, store.datapack_ids.recipe);
    w_str_slice(out, pool, store.datapack_ids.dialog);
    w_str_slice(out, pool, store.datapack_ids.worldgen_feature);
    w_str_slice(out, pool, store.datapack_ids.worldgen_template_pool);
}

fn r_u16_slice(inp: &mut &[u8]) -> Result<&'static [u16], ()> {
    let n = r_u32(inp)? as usize;
    let bytes = take(inp, n.checked_mul(2).ok_or(())?)?;
    let mut v = Vec::with_capacity(n);
    for c in bytes.chunks_exact(2) {
        v.push(u16::from_le_bytes([c[0], c[1]]));
    }
    Ok(v.leak())
}

fn decode_store(pool: &'static str, inp: &mut &[u8]) -> Result<DataStore, ()> {
    let state_count = r_u32(inp)? as usize;
    let block_count = r_u32(inp)? as usize;
    let item_count = r_u32(inp)? as usize;
    let entity_count = r_u32(inp)? as usize;

    let instruments = r_str_slice(pool, inp)?;
    let sound_types = r_str_slice(pool, inp)?;

    let state_block = r_u16_slice(inp)?;
    let state_physics_idx = r_u16_slice(inp)?;
    let shape_idx = r_u16_slice(inp)?;
    let collision_idx = r_u16_slice(inp)?;
    let occlusion_idx = r_u16_slice(inp)?;

    let sr_len = r_u32(inp)? as usize;
    let mut sr = Vec::with_capacity(sr_len);
    for _ in 0..sr_len {
        sr.push((r_u32(inp)?, r_u32(inp)?));
    }
    let shape_ranges: &'static [(u32, u32)] = sr.leak();

    let sf_len = r_u32(inp)? as usize;
    let mut sf = Vec::with_capacity(sf_len);
    for _ in 0..sf_len {
        sf.push(Aabb {
            min_x: r_f64(inp)?,
            min_y: r_f64(inp)?,
            min_z: r_f64(inp)?,
            max_x: r_f64(inp)?,
            max_y: r_f64(inp)?,
            max_z: r_f64(inp)?,
        });
    }
    let shape_flat: &'static [Aabb] = sf.leak();

    let phys_len = r_u32(inp)? as usize;
    let mut phys = Vec::with_capacity(phys_len);
    for _ in 0..phys_len {
        phys.push(decode_physics(inp)?);
    }
    let physics_unique: &'static [BlockStatePhysics] = phys.leak();

    // Blocks.
    let blk_len = r_u32(inp)? as usize;
    let mut blocks = Vec::with_capacity(blk_len);
    let mut blocks_by_name = Vec::with_capacity(blk_len);
    let mut blocks_by_item = FxHashMap::default();
    for _ in 0..blk_len {
        let id = r_u16(inp)?;
        let name = r_str(pool, inp)?;
        let item = r_opt_str(pool, inp)?;
        let property_keys = r_str_slice(pool, inp)?;
        let pv_len = r_u32(inp)? as usize;
        let mut pv = Vec::with_capacity(pv_len);
        for _ in 0..pv_len {
            pv.push(r_str_slice(pool, inp)?);
        }
        let prop_strides = r_u16_slice(inp)?;
        let state_min = r_u16(inp)?;
        let state_max = r_u16(inp)?;
        let default_state = r_u16(inp)?;
        let has_block_entity = r_u8(inp)? != 0;
        let block_entity_type = r_opt_str(pool, inp)?;
        let reschedules_water_on_shape = r_u8(inp)? != 0;
        if let Some(it) = item {
            blocks_by_item.insert(it, id);
        }
        blocks_by_name.push((name, id));
        blocks.push(BlockRecord {
            id,
            name,
            item,
            property_keys,
            property_values: pv.leak(),
            prop_strides,
            state_min,
            state_max,
            default_state,
            has_block_entity,
            block_entity_type,
            reschedules_water_on_shape,
        });
    }
    blocks_by_name.sort();

    // Items.
    let it_len = r_u32(inp)? as usize;
    let mut items = Vec::with_capacity(it_len);
    let mut items_by_name = Vec::with_capacity(it_len);
    for _ in 0..it_len {
        let id = r_u16(inp)?;
        let name = r_str(pool, inp)?;
        let max_stack_size = r_u16(inp)?;
        items_by_name.push((name, id));
        items.push(ItemRecord {
            id,
            name,
            max_stack_size,
        });
    }
    items_by_name.sort();
    let ic_len = r_u32(inp)? as usize;
    let mut item_components = Vec::with_capacity(ic_len);
    for _ in 0..ic_len {
        item_components.push(r_opt_str(pool, inp)?);
    }

    // Entities.
    let ent_len = r_u32(inp)? as usize;
    let mut entities = Vec::with_capacity(ent_len);
    let mut entities_by_name = Vec::with_capacity(ent_len);
    for _ in 0..ent_len {
        let id = r_u16(inp)?;
        let name = r_str(pool, inp)?;
        let width = r_f32(inp)?;
        let height = r_f32(inp)?;
        let eye_height = r_f32(inp)?;
        let category = r_str(pool, inp)?;
        let client_tracking_range = r_u8(inp)?;
        let update_interval = r_u32(inp)?;
        let flags = r_u8(inp)?;
        let loot_table = r_opt_str(pool, inp)?;
        entities_by_name.push((name, id));
        entities.push(EntityTypeRecord {
            id,
            name,
            width,
            height,
            eye_height,
            category,
            client_tracking_range,
            update_interval,
            can_summon: (flags & 1) != 0,
            can_serialize: (flags & 2) != 0,
            fire_immune: (flags & 4) != 0,
            can_spawn_far_from_player: (flags & 8) != 0,
            allowed_in_peaceful: (flags & 16) != 0,
            track_deltas: (flags & 32) != 0,
            vanilla_features: (flags & 64) != 0,
            loot_table,
        });
    }
    entities_by_name.sort();

    // EntityDataTables.
    let lay_len = r_u32(inp)? as usize;
    let mut layouts = FxHashMap::with_capacity_and_hasher(lay_len, Default::default());
    for _ in 0..lay_len {
        let k = r_str(pool, inp)?;
        let n = r_u32(inp)? as usize;
        let mut pairs = Vec::with_capacity(n);
        for _ in 0..n {
            pairs.push((r_u8(inp)?, r_u8(inp)?));
        }
        layouts.insert(k, &*pairs.leak());
    }
    let cls_len = r_u32(inp)? as usize;
    let mut classes = FxHashMap::with_capacity_and_hasher(cls_len, Default::default());
    for _ in 0..cls_len {
        let k = r_str(pool, inp)?;
        let cls = r_str_slice(pool, inp)?;
        classes.insert(k, cls);
    }
    let mob_len = r_u32(inp)? as usize;
    let mut mobs = FxHashSet::with_capacity_and_hasher(mob_len, Default::default());
    for _ in 0..mob_len {
        mobs.insert(r_str(pool, inp)?);
    }

    // Registries.
    let reg_len = r_u32(inp)? as usize;
    let mut registries = Vec::with_capacity(reg_len);
    for _ in 0..reg_len {
        let name = r_str(pool, inp)?;
        let entries_by_id = r_str_slice(pool, inp)?;
        let default = r_opt_str(pool, inp)?;
        let mut by_name: Vec<(&'static str, i32)> = entries_by_id
            .iter()
            .enumerate()
            .map(|(id, &en)| (en, id as i32))
            .collect();
        by_name.sort();
        registries.push(RegistryTable {
            name,
            entries_by_id,
            entries_by_name: by_name.leak(),
            default,
        });
    }

    // Synced registries.
    let sync_len = r_u32(inp)? as usize;
    let mut synced_registries = Vec::with_capacity(sync_len);
    let mut synced_all = Vec::with_capacity(sync_len);
    let mut synced_by_name = Vec::with_capacity(sync_len);
    for _ in 0..sync_len {
        let name = r_str(pool, inp)?;
        let entries = r_str_slice(pool, inp)?;
        let data = r_str_slice(pool, inp)?;
        synced_registries.push((name, entries));
        synced_all.push(SyncedRegistry {
            name,
            entries,
            data,
        });
        let mut pairs: Vec<(&'static str, u16)> = entries
            .iter()
            .enumerate()
            .map(|(i, &e)| (e, i as u16))
            .collect();
        pairs.sort();
        synced_by_name.push(SyncedLookup {
            name,
            entries_by_name: pairs.leak(),
        });
    }
    synced_by_name.sort_by_key(|s| s.name);

    // Tags.
    let tr_len = r_u32(inp)? as usize;
    let mut tags_all = Vec::with_capacity(tr_len);
    let mut tags_sorted = Vec::with_capacity(tr_len);
    for _ in 0..tr_len {
        let rname = r_str(pool, inp)?;
        let t_len = r_u32(inp)? as usize;
        let mut all_list = Vec::with_capacity(t_len);
        let mut sorted_list = Vec::with_capacity(t_len);
        for _ in 0..t_len {
            let tname = r_str(pool, inp)?;
            let id_len = r_u32(inp)? as usize;
            let mut i32s = Vec::with_capacity(id_len);
            let mut u16s = Vec::with_capacity(id_len);
            for _ in 0..id_len {
                let id = r_i32(inp)?;
                i32s.push(id);
                u16s.push(id as u16);
            }
            u16s.sort();
            all_list.push((tname, &*i32s.leak()));
            sorted_list.push((tname, &*u16s.leak()));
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

    // Block transformers.
    let bt_len = r_u32(inp)? as usize;
    let mut block_transformer_json = Vec::with_capacity(bt_len);
    for _ in 0..bt_len {
        let name = r_str(pool, inp)?;
        let json = r_str(pool, inp)?;
        block_transformer_json.push((name, json));
    }

    let command_roots = r_str_slice(pool, inp)?;
    let datapack_ids = DatapackIdTables {
        loot_table: r_str_slice(pool, inp)?,
        predicate: r_str_slice(pool, inp)?,
        recipe: r_str_slice(pool, inp)?,
        dialog: r_str_slice(pool, inp)?,
        worldgen_feature: r_str_slice(pool, inp)?,
        worldgen_template_pool: r_str_slice(pool, inp)?,
    };

    if !inp.is_empty() {
        return Err(());
    }

    Ok(DataStore {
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
        block_tables: BlockTables {
            blocks,
            blocks_by_name,
            blocks_by_item,
        },
        item_tables: ItemTables {
            items,
            by_name: items_by_name.leak(),
        },
        item_components,
        entity_tables: EntityTables {
            entities,
            by_name: entities_by_name.leak(),
        },
        entity_data: EntityDataTables {
            layouts,
            classes,
            mobs,
        },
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mmap_cache_round_trip_matches_json_store() {
        let base_dir = crate::runtime::resolve_data_dir().expect("resolve vanilla-data");
        let fresh = DataStore::load_from_json(&base_dir).expect("load_from_json");
        try_write(&base_dir, &fresh);
        let cached = try_load(&base_dir).expect("mmap cache should load after write");

        assert_eq!(fresh.state_count, cached.state_count);
        assert_eq!(fresh.block_count, cached.block_count);
        assert_eq!(fresh.item_count, cached.item_count);
        assert_eq!(fresh.entity_count, cached.entity_count);
        assert_eq!(fresh.instruments, cached.instruments);
        assert_eq!(fresh.sound_types, cached.sound_types);
        assert_eq!(fresh.state_block, cached.state_block);
        assert_eq!(fresh.state_physics_idx, cached.state_physics_idx);
        assert_eq!(fresh.physics_unique.len(), cached.physics_unique.len());
        assert_eq!(fresh.shape_idx, cached.shape_idx);
        assert_eq!(fresh.collision_idx, cached.collision_idx);
        assert_eq!(fresh.occlusion_idx, cached.occlusion_idx);
        assert_eq!(fresh.shape_ranges, cached.shape_ranges);
        assert_eq!(fresh.shape_flat.len(), cached.shape_flat.len());
        assert_eq!(fresh.block_tables.blocks.len(), cached.block_tables.blocks.len());
        assert_eq!(fresh.item_tables.items.len(), cached.item_tables.items.len());
        assert_eq!(fresh.entity_tables.entities.len(), cached.entity_tables.entities.len());
        assert_eq!(fresh.registries.len(), cached.registries.len());
        assert_eq!(fresh.synced_all.len(), cached.synced_all.len());
        assert_eq!(fresh.tags_all.len(), cached.tags_all.len());
        assert_eq!(fresh.command_roots, cached.command_roots);
        // Verify physics deduplication actually collapsed 28k+ states significantly.
        assert!(
            fresh.physics_unique.len() * 4 < fresh.state_count,
            "expected >4x physics dedup, got {} unique for {} states",
            fresh.physics_unique.len(),
            fresh.state_count
        );
    }

    #[test]
    fn owned_slice_cache_round_trip_matches_mmap_store() {
        let base_dir = crate::runtime::resolve_data_dir().expect("resolve vanilla-data");
        let fresh = DataStore::load_from_json(&base_dir).expect("load_from_json");
        try_write(&base_dir, &fresh);
        let mmap_cached = try_load(&base_dir).expect("mmap cache should load after write");

        let raw = fs::read(base_dir.join(CACHE_FILE)).expect("read beichen-data.bin");
        // Reject corrupted magic/fingerprint without leaking.
        let mut bad_magic = raw.clone();
        bad_magic[0] ^= 0xff;
        assert!(try_load_from_bytes(&base_dir, bad_magic.into_boxed_slice()).is_none());
        let mut bad_fp = raw.clone();
        bad_fp[8] ^= 0xff;
        assert!(try_load_from_bytes(&base_dir, bad_fp.into_boxed_slice()).is_none());

        let owned = try_load_from_bytes(&base_dir, raw.into_boxed_slice())
            .expect("owned-slice decode should match host beichen-data.bin");
        assert_eq!(mmap_cached.state_count, owned.state_count);
        assert_eq!(mmap_cached.block_count, owned.block_count);
        assert_eq!(mmap_cached.item_count, owned.item_count);
        assert_eq!(mmap_cached.entity_count, owned.entity_count);
        assert_eq!(mmap_cached.instruments, owned.instruments);
        assert_eq!(mmap_cached.sound_types, owned.sound_types);
        assert_eq!(mmap_cached.state_block, owned.state_block);
        assert_eq!(mmap_cached.state_physics_idx, owned.state_physics_idx);
        assert_eq!(mmap_cached.physics_unique.len(), owned.physics_unique.len());
        assert_eq!(mmap_cached.shape_idx, owned.shape_idx);
        assert_eq!(mmap_cached.collision_idx, owned.collision_idx);
        assert_eq!(mmap_cached.occlusion_idx, owned.occlusion_idx);
        assert_eq!(mmap_cached.shape_ranges, owned.shape_ranges);
        assert_eq!(mmap_cached.shape_flat.len(), owned.shape_flat.len());
        assert_eq!(mmap_cached.block_tables.blocks.len(), owned.block_tables.blocks.len());
        assert_eq!(mmap_cached.item_tables.items.len(), owned.item_tables.items.len());
        assert_eq!(mmap_cached.entity_tables.entities.len(), owned.entity_tables.entities.len());
        assert_eq!(mmap_cached.registries.len(), owned.registries.len());
        assert_eq!(mmap_cached.synced_all.len(), owned.synced_all.len());
        assert_eq!(mmap_cached.tags_all.len(), owned.tags_all.len());
        assert_eq!(mmap_cached.command_roots, owned.command_roots);
    }
}
