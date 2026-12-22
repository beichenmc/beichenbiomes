//! `EntityStorage` port — storage
//! EntityStorage (26.1.2), reading/writing the per-chunk entity
//! compound in a second Anvil region set under `<dimension>/entities/`.
//!
//! Vanilla builds it from the *same* folder as the chunk storage
//! (`ServerLevel` → `new EntityStorage(new SimpleRegionStorage(storageInfo,
//! storageFolderPath.resolve("entities"), dsync, …), …)`), so the region
//! directory here is the sibling `entities/` of the resolved chunk
//! `region/` dir. The on-disk unit is `ChunkEntities`:
//!
//! ```snbt
//! {DataVersion: <nbt data version>, Position: [I; x, z], Entities: [ {…}, … ]}
//! ```
//!
//! (`EntityStorage.loadEntities` reads `Position`/`Entities`;
//! `EntityStorage.storeEntities` writes `NbtUtils.addCurrentDataVersion` +
//! `Entities` + `store("Position", ChunkPos.CODEC, pos)`.)
//!
//! An empty chunk is stored as *nothing*: `IOWorker.STORE_EMPTY` is a null
//! tag supplier (`IOWorker`) and `RegionFileStorage.write(pos, null)`
//! clears the chunk entry — so "save an empty chunk" == delete the entry.

use std::path::{Path, PathBuf};

use mc_data::math::ChunkPos;
use mc_nbt::{Compound, List, Tag};
use mc_world::{ReadScratch, RegionCache};

/// `EntityStorage.ENTITIES_TAG`.
pub const ENTITIES_TAG: &str = "Entities";
/// `EntityStorage.POSITION_TAG`.
pub const POSITION_TAG: &str = "Position";

/// The `entities/` region directory for a world, given the resolved chunk
/// `region/` directory (`SimpleRegionStorage` gets
/// `storageFolderPath.resolve("entities")` while the chunk store gets
/// `…resolve("region")` from the same `storageFolderPath`).
pub fn entity_dir(chunk_region_dir: &Path) -> PathBuf {
    match chunk_region_dir.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join("entities"),
        _ => PathBuf::from("entities"),
    }
}

/// `EntityStorage.loadEntities` decode half: the `Entities` list of a stored
/// chunk compound → the raw entity compounds (each still carrying its `id`).
/// `Position` is validated the way vanilla reports it (mismatch = warn).
pub fn parse_entities(tag: &Compound, expected: ChunkPos) -> Result<Vec<Compound>, String> {
    if let Some(pos) = read_chunk_pos(tag) {
        if pos != expected {
            tracing::warn!(
                "entity file at {expected:?} is in the wrong location (expected {expected:?}, got {pos:?})"
            );
        }
    }
    let Some(list) = tag.get_list(ENTITIES_TAG) else {
        return Ok(Vec::new());
    };
    // The entity fixers run at the file's DataVersion (`mc_world::datafix::fix_entity`). A file without
    // one is read as stored, the same as the chunk loader does without a DataVersion.
    let from = tag.get_int("DataVersion");
    let mut out = Vec::with_capacity(list.len());
    for entry in list.iter() {
        match entry {
            Tag::Compound(c) => {
                let mut entity = c.clone();
                if let Some(from) = from {
                    mc_world::datafix::fix_entity(&mut entity, from);
                }
                out.push(entity);
            }
            // `loadEntitiesRecursive` skips non-compound entries silently
            // (the codec drops them).
            _ => tracing::warn!("entity list at {expected:?} has a non-compound entry"),
        }
    }
    Ok(out)
}

/// `EntityStorage.storeEntities` encode half: one chunk's entity compounds →
/// the stored `{DataVersion, Position, Entities}` compound.
pub fn chunk_entities_nbt(pos: ChunkPos, entities: Vec<Compound>) -> Compound {
    let mut tag = Compound::new();
    tag.put_int("DataVersion", mc_world::DATA_VERSION);
    tag.insert(POSITION_TAG, chunk_pos_tag(pos));
    tag.put_list(
        ENTITIES_TAG,
        List::from_vec(entities.into_iter().map(Tag::Compound).collect()),
    );
    tag
}

/// `ChunkPos.CODEC` over NBT: `[I; x, z]` (`ChunkPos` packs to a long
/// for the *game* codec; the `Position` field of a stored chunk is the
/// 2-int array).
pub fn chunk_pos_tag(pos: ChunkPos) -> Tag {
    Tag::IntArray(vec![pos.x, pos.z])
}

/// Read the stored `Position` (`[I; x, z]`; a packed long is also accepted
/// for older files).
pub fn read_chunk_pos(tag: &Compound) -> Option<ChunkPos> {
    match tag.get(POSITION_TAG)? {
        Tag::IntArray(v) if v.len() >= 2 => Some(ChunkPos::new(v[0], v[1])),
        Tag::Long(packed) => Some(ChunkPos::new((packed >> 32) as i32, *packed as i32)),
        _ => None,
    }
}

/// Region-key partition `(chunk >> 5)` — same scheme as `chunkio`.
pub fn region_key(pos: ChunkPos) -> (i32, i32) {
    (pos.x >> 5, pos.z >> 5)
}

/// Read one entity chunk from the entity region set (`EntityStorage.
/// loadEntities` minus the deserializer queue — the caller decodes
/// off-thread, so the byte read *and* the NBT parse live in this call).
/// `Ok(None)` = no stored entry (`emptyChunk`).
pub fn load_entity_chunk(
    files: &mut RegionCache,
    pos: ChunkPos,
    scratch: &mut ReadScratch,
) -> Result<Option<Vec<Compound>>, String> {
    let key = region_key(pos);
    let Some(rf) = files
        .get_or_open(key, false)
        .map_err(|e| format!("open {key:?}: {e}"))?
    else {
        return Ok(None);
    };
    let Some(bytes) = rf.read_chunk(pos, scratch).map_err(|e| format!("read {pos:?}: {e}"))? else {
        return Ok(None);
    };
    let (_name, tag) = mc_nbt::read_named(bytes).map_err(|e| format!("nbt {pos:?}: {e}"))?;
    parse_entities(&tag, pos).map(Some)
}

/// Write (or clear) one entity chunk. `nbt: None` is vanilla `STORE_EMPTY` —
/// the region entry is deleted (`IOWorker.STORE_EMPTY` → null tag →
/// `RegionFileStorage.write(pos, null)` → `clear`). The payload is
/// pre-serialized by the tick thread (`chunk_entities_nbt` +
/// `mc_nbt::write_named`), so workers stay purely I/O. `fixed_timestamp`
/// stamps the region header deterministically instead of with the wall clock
/// (`RegionFile::set_fixed_timestamp`; `None` = vanilla behaviour).
pub fn save_entity_chunk(
    files: &mut RegionCache,
    pos: ChunkPos,
    nbt: Option<&[u8]>,
    fixed_timestamp: Option<i32>,
) -> Result<(), String> {
    let key = region_key(pos);
    match nbt {
        None => {
            let Some(rf) = files
                .get_or_open(key, false)
                .map_err(|e| format!("open {key:?}: {e}"))?
            else {
                return Ok(());
            };
            rf.set_fixed_timestamp(fixed_timestamp);
            rf.clear(pos).map_err(|e| format!("clear {pos:?}: {e}"))
        }
        Some(bytes) => {
            let rf = files
                .get_or_open(key, true)
                .map_err(|e| format!("open {key:?}: {e}"))?
                .ok_or_else(|| format!("cannot create entity region {key:?}"))?;
            rf.set_fixed_timestamp(fixed_timestamp);
            rf.write_chunk(pos, bytes).map_err(|e| format!("write {pos:?}: {e}"))
        }
    }
}
