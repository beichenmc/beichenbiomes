//! Chunk ⇄ Anvil NBT conversion (`storage
//! SerializableChunkData`, `parse`/`write`).
//!
//! `LastUpdate`, `InhabitedTime`, `status`, `sections` (list of `{Y,
//! block_states:{palette,data}, biomes:{palette,data}, BlockLight,
//! SkyLight}`), `isLightOn`, `block_entities`, `entities`, `Heightmaps`
//! (`WORLD_SURFACE`, `OCEAN_FLOOR`, `MOTION_BLOCKING`,
//! `MOTION_BLOCKING_NO_LEAVES`, + WG variants on protochunks),
//! `PostProcessing`, `structures`, `block_ticks`, `fluid_ticks`,
//! `blending_data`, `below_zero_retrogen`, `UpgradeData`, `carving_mask`.
//! Keys we don't model are preserved in `Chunk::extra` and written back
//! verbatim.
//!
//! Unknown block/biome names map to air/plains with a warning (vanilla
//! errors via `byIdOrThrow`; the assignment asks for degrade-and-warn).

use mc_data::block::{state_from_name_and_props, BlockState};
use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::{Compound, List, Tag};

use crate::chunk::{BlendingPacked, Chunk, HeightRange};
use crate::container::{ContainerKind, PalettedContainer};
use crate::heightmap::{HeightmapKind, HEIGHTMAP_KINDS};
use crate::light::{LightData, LAYER_BYTES, SectionLight};
use crate::section::Section;

/// Anvil `DataVersion` for 26.1.2 (`DetectedVersion`: DataVersion 4790).
/// Mirrors `mc-data`'s generated meta so the two can't drift.
pub const DATA_VERSION: i32 = mc_data::DATA_VERSION;

/// The only fixer that can synthesize blending data for a chunk without it.
const BLENDING_DATA_FIX_VERSION: i32 = 4997;

#[derive(Debug, thiserror::Error)]
pub enum ChunkNbtError {
    #[error("chunk NBT has no Status — not a chunk")]
    NotAChunk,
    #[error("paletted container error: {0}")]
    Container(#[from] crate::container::ContainerError),
}

/// Synced biome index -> registry name (`biomes.holderByNameCodec` reversed).
fn biome_name(id: u16) -> Option<&'static str> {
    crate::biome_name(id)
}

fn biome_to_nbt(id: u16) -> Tag {
    Tag::String(biome_name(id).unwrap_or("minecraft:plains").to_string())
}

fn biome_from_nbt(tag: &Tag, chunk: ChunkPos, sec_y: i32) -> Option<u16> {
    match tag {
        Tag::String(name) => {
            let name = if name.contains(':') {
                name.clone()
            } else {
                format!("minecraft:{name}")
            };
            mc_data::synced::biome_id(&name).or_else(|| {
                tracing::warn!(
                    "chunk {}:{} section {sec_y}: unknown biome '{name}' -> plains",
                    chunk.x,
                    chunk.z
                );
                Some(crate::biome_plains())
            })
        }
        // Pre-26 chunks can embed full biome data; we don't model holders.
        _ => {
            tracing::warn!("chunk {}:{} section {sec_y}: non-string biome entry", chunk.x, chunk.z);
            Some(crate::biome_plains())
        }
    }
}

fn as_compound(t: &Tag) -> Option<&Compound> {
    match t {
        Tag::Compound(c) => Some(c),
        _ => None,
    }
}

fn as_str(t: &Tag) -> Option<&str> {
    match t {
        Tag::String(s) => Some(s),
        _ => None,
    }
}

#[allow(dead_code)]
fn u8s_to_i8s(d: &[u8; LAYER_BYTES]) -> Vec<i8> {
    d.iter().map(|&b| b as i8).collect()
}

fn tag_to_block_state(tag: &Tag, chunk: ChunkPos, sec_y: i32) -> Option<u16> {
    // 26.3 palette entries (`StateHolder.codec`, StateHolder, and
    // `BlockState.CODEC`): a property-less state is its bare id, or the compound
    // `{"": id}` the chunk writer emits for it; a state with properties is the
    // compound `{id, properties}`. The 26.2 `{Name, Properties}` map is also read.
    let (name, props) = match tag {
        Tag::String(name) => (name.as_str(), None),
        Tag::Compound(c) => {
            if let Some(id) = c.get_str("id") {
                (id, c.get_compound("properties"))
            } else if let Some(name) = c.get_str("Name") {
                (name, c.get_compound("Properties"))
            } else if let Some(id) = c.get_str("") {
                (id, None)
            } else {
                tracing::warn!("chunk {}:{} section {sec_y}: block state without an id", chunk.x, chunk.z);
                return Some(BlockState::AIR.0);
            }
        }
        _ => {
            tracing::warn!("chunk {}:{} section {sec_y}: non-block-state palette entry", chunk.x, chunk.z);
            return Some(BlockState::AIR.0);
        }
    };
    let props: Vec<(&str, &str)> = props
        .map(|c| c.iter().filter_map(|(k, v)| as_str(v).map(|sv| (k, sv))).collect())
        .unwrap_or_default();
    Some(
        state_from_name_and_props(name, &props)
            .unwrap_or_else(|| {
                tracing::warn!("chunk {}:{} section {sec_y}: unknown block '{name}'", chunk.x, chunk.z);
                BlockState::AIR
            })
            .0,
    )
}

fn nibble_layer(tag: &Compound, key: &str) -> Option<LightData> {
    tag.get_byte_array(key).map(|bytes| {
        if bytes.len() == LAYER_BYTES {
            let first = bytes[0] as u8;
            if first == 0 && bytes.iter().all(|&b| b == 0) {
                return LightData::DataZero;
            }
            if first != 0
                && (first & 0xF) == (first >> 4)
                && bytes.iter().all(|&b| b as u8 == first)
            {
                return LightData::Filled(first & 0xF);
            }
            let mut arr = Box::new([0u8; LAYER_BYTES]);
            for (d, &b) in arr.iter_mut().zip(bytes.iter()) {
                *d = b as u8;
            }
            LightData::from_bytes(arr)
        } else {
            tracing::warn!("{key} has {} bytes, expected {LAYER_BYTES}", bytes.len());
            LightData::Absent
        }
    })
}

/// True iff `tag` is the canonical empty structures skeleton `{starts:{}, References:{}}`
/// (which `chunk_to_nbt` and `write_chunk_nbt_bytes` synthesize automatically on save).
fn is_empty_structures(tag: &Tag) -> bool {
    let Tag::Compound(c) = tag else { return false };
    c.iter().all(|(k, v)| match (k, v) {
        ("starts" | "References", Tag::Compound(sub)) => sub.is_empty(),
        _ => false,
    })
}

/// Strip the 4 modeled final heightmap keys from a `Heightmaps` tag so `Chunk::extra`
/// does not duplicate `Chunk::heightmaps` (~2 KiB/chunk). Preserves any non-final keys
/// (such as `_WG` proto-chunk heightmaps) or non-compound values verbatim.
fn strip_final_heightmaps(tag: &Tag) -> Option<Tag> {
    let Tag::Compound(c) = tag else {
        return Some(tag.clone());
    };
    let mut kept = Compound::new();
    for (k, v) in c.iter() {
        if HEIGHTMAP_KINDS.iter().any(|kind| kind.nbt_key() == k) {
            continue;
        }
        kept.insert(k, v.clone());
    }
    if kept.is_empty() {
        None
    } else {
        Some(Tag::Compound(kept))
    }
}

/// DataFixer `MergeTerrainChunkStatusFix` (DataVersion 5013, MergeTerrainChunkStatusFix):
/// the 26.2 terrain statuses `carvers` (final) and `noise`/`surface` (intermediate) become
/// 26.3's `terrain` and `biomes`. An intermediate chunk loses its root `Heightmaps` and
/// `blending_data` and its block states: every section, or only those below y = 0 when the
/// below-zero retrogen target is final. The status merge applies to a chunk saved before 5013.
///
/// The other 26.x fixers up to 5023 are in [`crate::datafix`], whose table gives each fixer and its
/// decision. The chunk-level part runs here: block entities (their item data) and `BlendingDataNoValueHeightFix`
/// (5009, `blending_data.heights`). `BlendingDataFix` (4997) is above. `BlockStateFieldNamesFix` (5006) renames
/// palette `Name`/`Properties` to `id`/`properties`, which the palette reader accepts in both shapes.
/// `RemoveBlockEntityTagFix` (4885) drops `minecraft:bed` block entities, and the loader drops them too because
/// the 26.3 block entity registry has no bed (`block_entity_type`). `PotDecorationsBlockEntityUnflatteningFix`
/// (4996) rewrites the 26.2 `sherds` string list, which `decorated_pot::from_nbt` reads directly.
pub fn datafix_chunk(tag: &Compound) -> Option<Compound> {
    datafix_chunk_in(tag, true)
}

/// [`datafix_chunk`] for a chunk of the given dimension. `overworld` gates `BlendingDataFix`, the
/// only fixer here that reads the dimension (`isOverworld`, BlendingDataFix).
pub fn datafix_chunk_in(tag: &Compound, overworld: bool) -> Option<Compound> {
    const INTERMEDIATE: [&str; 2] = ["minecraft:noise", "minecraft:surface"];
    fn namespaced(id: &str) -> String {
        if id.contains(':') { id.to_string() } else { format!("minecraft:{id}") }
    }
    fn fix_status(status: &str) -> String {
        if status == "minecraft:carvers" {
            "minecraft:terrain".to_string()
        } else if INTERMEDIATE.contains(&status) {
            "minecraft:biomes".to_string()
        } else {
            status.to_string()
        }
    }

    /// `BlendingDataFix` (4997, BlendingDataFix): an overworld chunk saved before 4997
    /// gets `blending_data` from its status. A status outside the skip list blends over the whole
    /// 384-block column (`updateBlendingData(chunk, 384, -64)`); a skipped status blends only when
    /// its `below_zero_retrogen` target does (`256, 0`). The blending it writes carries no heights.
    fn blending_data_fix(out: &mut Compound, tag: &Compound, overworld: bool) {
        const SKIP: [&str; 4] = [
            "minecraft:empty",
            "minecraft:structure_starts",
            "minecraft:structure_references",
            "minecraft:biomes",
        ];
        out.remove("blending_data");
        if !overworld {
            return;
        }
        let Some(status) = tag.get_str("Status") else { return };
        if !SKIP.contains(&namespaced(status).as_str()) {
            out.insert("blending_data", Tag::Compound(blending_span(-64, 384)));
        } else if let Some(retrogen) = tag.get_compound("below_zero_retrogen") {
            let target = namespaced(retrogen.get_str("target_status").unwrap_or("minecraft:empty"));
            if !SKIP.contains(&target.as_str()) {
                out.insert("blending_data", Tag::Compound(blending_span(0, 256)));
            }
        }
    }
    // A chunk without DataVersion keeps today's behaviour: no fixes. Vanilla reads a missing version as -1
    // and runs every fixer (`NbtUtils.getDataVersion`, NbtUtils); this port does not change that.
    let version = tag.get_int("DataVersion")?;
    if version >= DATA_VERSION {
        return None;
    }
    let mut out = tag.clone();
    if version < BLENDING_DATA_FIX_VERSION {
        blending_data_fix(&mut out, tag, overworld);
    }
    crate::datafix::fix_chunk(&mut out, version);
    if version >= 5013 {
        // Past the status merge only the item and block-entity fixes after 5013 can apply. A chunk
        // they leave alone stays the caller's: `None` = untouched, as for a current chunk.
        return (out != *tag).then_some(out);
    }
    let old = namespaced(tag.get_str("Status").unwrap_or("minecraft:empty"));
    out.put_str("Status", fix_status(&old));
    let mut old_target: Option<String> = None;
    if let Some(retrogen) = tag.get_compound("below_zero_retrogen") {
        let target = namespaced(retrogen.get_str("target_status").unwrap_or("minecraft:empty"));
        let mut fixed = retrogen.clone();
        fixed.put_str("target_status", fix_status(&target));
        out.put_compound("below_zero_retrogen", fixed);
        old_target = Some(target);
    }
    let status_intermediate = INTERMEDIATE.contains(&old.as_str());
    let target_intermediate = old_target.as_deref().is_some_and(|t| INTERMEDIATE.contains(&t));
    if status_intermediate || target_intermediate {
        let only_below_zero = old_target.is_some() && !target_intermediate;
        out.remove("Heightmaps");
        out.remove("blending_data");
        if let Some(Tag::List(sections)) = out.get_mut("sections") {
            for section in sections.0.iter_mut() {
                let Tag::Compound(sec) = section else { continue };
                if sec.get_byte("Y").unwrap_or(0) >= 0 && only_below_zero {
                    continue;
                }
                sec.remove("block_states");
            }
        }
    }
    Some(out)
}

/// `BlendingData.CELL_COLUMN_COUNT` (BlendingData): 7 inside plus 9 outside columns, 16 in all
/// (`QUARTS_PER_SECTION` is 4). Read from the 26.3 JVM by tools/worldgen-probe/blending.
const BLENDING_CELL_COLUMN_COUNT: usize = 16;

/// The `blending_data` span for `minY` and `height` blocks: `SectionPos.blockToSectionCoord` of
/// both ends (BlendingDataFix, `updateBlendingData`).
fn blending_span(min_y: i32, height: i32) -> Compound {
    let mut c = Compound::new();
    c.put_int("min_section", min_y >> 4);
    c.put_int("max_section", (min_y + height) >> 4);
    c
}

/// `BlendingData.Packed` from a chunk tag (BlendingData): the two section ints and the
/// optional `heights` list, which must hold `CELL_COLUMN_COUNT` floats (`validateArraySize`). A tag
/// that does not decode reads as no blending data.
fn read_blending(tag: &Compound) -> Option<BlendingPacked> {
    read_blending_packed(tag.get_compound("blending_data")?)
}

/// `BlendingData.Packed` fields of the `blending_data` compound itself —
/// split out so the streaming reader runs it on the one field it
/// materializes.
fn read_blending_packed(b: &Compound) -> Option<BlendingPacked> {
    let (Some(min_section), Some(max_section)) = (b.get_int("min_section"), b.get_int("max_section")) else {
        tracing::warn!("blending_data: min_section/max_section missing or not ints; blending data discarded");
        return None;
    };
    let heights = match b.get("heights") {
        None => None,
        Some(Tag::List(list)) => {
            let mut out = Vec::with_capacity(list.0.len());
            for v in list.0.iter() {
                match v {
                    Tag::Float(f) => out.push(*f),
                    Tag::Double(d) => out.push(*d as f32),
                    _ => {
                        tracing::warn!("blending_data heights: non-numeric entry; blending data discarded");
                        return None;
                    }
                }
            }
            if out.len() != BLENDING_CELL_COLUMN_COUNT {
                tracing::warn!("blending_data heights: {} entries, expected {BLENDING_CELL_COLUMN_COUNT}", out.len());
                return None;
            }
            Some(out)
        }
        Some(_) => {
            tracing::warn!("blending_data heights: not a list; blending data discarded");
            return None;
        }
    };
    // Keys a newer build or a datapack added beside the modeled three are
    // kept verbatim and written back on save (see `BlendingPacked::extra`).
    let mut extra = Compound::new();
    for (k, v) in b.iter() {
        if !matches!(k, "min_section" | "max_section" | "heights") {
            extra.insert(k, v.clone());
        }
    }
    Some(BlendingPacked { min_section, max_section, heights, extra })
}

/// Old-region bitmap probe. Only a negative is final on the projected path:
/// the full decoder can reject chunks with malformed sections, and datafix
/// can synthesize or discard blending data on older chunks.
pub(crate) fn chunk_bytes_have_blending(bytes: &[u8], range: HeightRange) -> bool {
    let Ok([version, blending]) =
        mc_nbt::binary::read_named_fields(bytes, ["DataVersion", "blending_data"])
    else {
        return false;
    };
    let may_synthesize = range == HeightRange::OVERWORLD
        && matches!(version, Some(Tag::Int(v)) if v < BLENDING_DATA_FIX_VERSION);
    if !may_synthesize && !matches!(blending, Some(Tag::Compound(_))) {
        return false;
    }
    let Ok((_, root)) = mc_nbt::read_named(bytes) else { return false };
    let upgraded = datafix_chunk_in(&root, range == HeightRange::OVERWORLD);
    let tag = upgraded.as_ref().unwrap_or(&root);
    if stored_status(tag).is_empty() || read_blending(tag).is_none() {
        return false;
    }
    // Palette decoding is the only fallible part of building the Chunk.
    // Use the same decoder, but don't build a Chunk and compute heightmaps
    // or skylight sources merely to classify the saved record.
    let pos = ChunkPos::new(tag.get_int("xPos").unwrap_or(0), tag.get_int("zPos").unwrap_or(0));
    tag.get_list("sections").is_none_or(|sections| {
        sections.iter().filter_map(as_compound).all(|section| {
            let y = section.get_byte("Y").unwrap_or(0) as i32;
            read_section_palettes(section, pos, y).is_ok()
        })
    })
}

/// `BlendingData.Packed` as its `blending_data` compound (`Packed.CODEC`): the heights list is
/// written only when some column has a height (`BlendingData.pack`, BlendingData).
fn blending_to_nbt(b: &BlendingPacked) -> Compound {
    let mut c = Compound::new();
    c.put_int("min_section", b.min_section);
    c.put_int("max_section", b.max_section);
    if let Some(heights) = &b.heights {
        c.insert("heights", Tag::List(List(heights.iter().map(|h| Tag::Float(*h)).collect())));
    }
    for (k, v) in b.extra.iter() {
        if !matches!(k, "min_section" | "max_section" | "heights") {
            c.insert(k, v.clone());
        }
    }
    c
}

// Vanilla 26.4 writes lowercase `status`. Older worlds, including those
// produced by the first 26.4 BeichenMC release, use `Status` instead.
fn stored_status(tag: &Compound) -> &str {
    tag.get_str("status").or_else(|| tag.get_str("Status")).unwrap_or("")
}

/// `SerializableChunkData.parse` (SerializableChunkData) adapted to
/// our flat `Chunk` model. Returns `Ok(None)` for tags without a status
/// (vanilla returns null → the chunk is regenerated/skipped).
pub fn chunk_from_nbt(tag: &Compound, range: HeightRange) -> Result<Option<Chunk>, ChunkNbtError> {
    let upgraded = datafix_chunk_in(tag, range == HeightRange::OVERWORLD);
    let tag = upgraded.as_ref().unwrap_or(tag);
    let status = stored_status(tag);
    if status.is_empty() {
        return Ok(None);
    }
    let pos = ChunkPos {
        x: tag.get_int("xPos").unwrap_or(0),
        z: tag.get_int("zPos").unwrap_or(0),
    };
    let mut chunk = Chunk::new(pos, range);
    chunk.status = status.into();
    chunk.last_update = tag.get_long("LastUpdate").unwrap_or(0);
    chunk.inhabited_time = tag.get_long("InhabitedTime").unwrap_or(0);
    chunk.blending = read_blending(tag);
    chunk.light_correct = match tag.get("isLightOn") {
        Some(Tag::Byte(b)) => *b != 0,
        _ => false,
    };

    if let Some(sections_tag) = tag.get_list("sections") {
        let mut non_compound_sections = 0usize;
        for entry in sections_tag.0.iter() {
            let Some(section_tag) = as_compound(entry) else {
                non_compound_sections += 1;
                continue;
            };
            let y = section_tag.get_byte("Y").unwrap_or(0) as i32;
            // Sections outside the content range may still carry light
            // data (`LevelLightEngine.getMinLightSection` border rows).
            let min_section = chunk.range.min_section();
            let content_idx = (y >= min_section
                && y <= min_section + chunk.range.section_count() as i32 - 1)
                .then_some((y - min_section) as usize);
            let (states, biomes, states_extra, biomes_extra) =
                read_section_palettes(section_tag, pos, y)?;
            for key in ["block_states", "biomes"] {
                if section_tag.get(key).is_some() && section_tag.get_compound(key).is_none() {
                    tracing::warn!(
                        "chunk {}:{} section {y}: '{key}' is not a compound; container discarded",
                        pos.x, pos.z
                    );
                }
            }
            for key in ["SkyLight", "BlockLight"] {
                if section_tag.get(key).is_some() && section_tag.get_byte_array(key).is_none() {
                    tracing::warn!(
                        "chunk {}:{} section {y}: '{key}' is not a byte array; light layer discarded",
                        pos.x, pos.z
                    );
                }
            }
            let sky = nibble_layer(section_tag, "SkyLight").unwrap_or(LightData::Absent);
            let block = nibble_layer(section_tag, "BlockLight").unwrap_or(LightData::Absent);
            // One index space for content and border rows: the light
            // array is indexed by `sec_y - min_light_section` and its
            // length is `light_sections`, so the content check above
            // only decides whether the row also owns block/biome data.
            let light_idx = (y - chunk.range.min_light_section()) as usize;
            // Unknown section keys (and the containers' unknown keys)
            // survive a load-mutate-save round trip: on save they are
            // merged back into this section's row (see `chunk_to_nbt`).
            let mut extra = Compound::new();
            for (k, v) in section_tag.iter() {
                if !matches!(k, "Y" | "block_states" | "biomes" | "SkyLight" | "BlockLight") {
                    extra.insert((*k).to_string(), v.clone());
                }
            }
            if !states_extra.is_empty() {
                extra.insert("block_states", Tag::Compound(states_extra));
            }
            if !biomes_extra.is_empty() {
                extra.insert("biomes", Tag::Compound(biomes_extra));
            }
            // A light-only row (no content section owns it) also records
            // its stored layers: on save they are the fallback for a
            // slot the light engine left without a layer, so an
            // untouched stored border row (e.g. the End's Y=-1 row,
            // below `min_y`) round-trips instead of vanishing. A live
            // layer always wins over the record.
            if content_idx.is_none() {
                chunk.set_orphan_light(y, SectionLight { sky: sky.clone(), block: block.clone() });
            }
            if light_idx < chunk.light.len() {
                chunk.light[light_idx].sky = sky;
                chunk.light[light_idx].block = block;
                chunk.set_section_extra(y, extra);
            } else {
                // Outside the light range there is no live slot, but the
                // row itself is preserved (recorded light + unknown
                // keys above) and re-emitted on save after the modeled
                // rows — the warning records that it has no live slot.
                tracing::warn!(
                    "chunk {}:{}: section {y} outside light range",
                    pos.x,
                    pos.z
                );
                chunk.set_section_extra(y, extra);
            }
            if let Some(i) = content_idx {
                chunk.set_section(i, Some(Section::new(states, biomes).into_shared_arc()));
            }
        }
        if non_compound_sections > 0 {
            tracing::warn!(
                "chunk {}:{}: discarded {non_compound_sections} non-compound section entries",
                pos.x, pos.z
            );
        }
    }

    // Heightmaps: `status.heightmapsAfter()` — for `full`, FINAL_HEIGHTMAPS
    // (all four tracked kinds).
    if let Some(heightmaps_tag) = tag.get_compound("Heightmaps") {
        for &kind in &HEIGHTMAP_KINDS {
            if let Some(data) = heightmaps_tag.get_long_array(kind.nbt_key()) {
                chunk.set_heightmap_raw(kind, data);
            } else {
                chunk_missing_heightmap(&mut chunk, kind);
            }
        }
    } else {
        if tag.get("Heightmaps").is_some() {
            tracing::warn!(
                "chunk {}:{}: 'Heightmaps' is not a compound; heightmaps recomputed and the stored value discarded on save",
                pos.x, pos.z
            );
        }
        chunk.prime_heightmaps();
    }

    if let Some(list) = tag.get_list("block_entities") {
        block_entities_from_list(list, &mut chunk);
    }

    // `SerializableChunkData.read` → `unpackTicks` (`SerializableChunkData`): the pending block and fluid ticks.
    chunk.block_ticks = read_saved_ticks(tag, "block_ticks", pos);
    chunk.fluid_ticks = read_saved_ticks(tag, "fluid_ticks", pos);
    // `SerializableChunkData.read` → `addPackedPostProcess` (SerializableChunkData:
    // 306-309): one short list per section; an empty or missing list is no marks.
    if let Some(lists) = tag.get_list("PostProcessing") {
        let count = chunk.range.section_count();
        let mut dropped_non_short = 0usize;
        let mut dropped_sections = 0usize;
        for (section, entry) in lists.0.iter().enumerate() {
            let Tag::List(offsets) = entry else { continue };
            if section >= count {
                dropped_sections = lists.0.len() - section;
                break;
            }
            for v in &offsets.0 {
                if let Tag::Short(p) = v {
                    chunk.push_post_processing(section, *p as u16);
                } else {
                    dropped_non_short += 1;
                }
            }
        }
        if dropped_non_short > 0 || dropped_sections > 0 {
            tracing::warn!(
                "chunk {}:{}: PostProcessing discarded {dropped_non_short} non-short entries and {dropped_sections} sections beyond the section count",
                pos.x, pos.z
            );
        }
    }

    // Preserve everything we don't model (incl. non-empty structures,
    // UpgradeData, entities, carving_mask, non-final Heightmaps WG types).
    for (k, v) in tag.iter() {
        match k {
            "DataVersion" | "xPos" | "yPos" | "zPos" | "LastUpdate" | "InhabitedTime"
            | "status" | "Status" | "sections" | "isLightOn" | "block_entities" | "PostProcessing" | "blending_data"
            | "block_ticks" | "fluid_ticks" => {}
            "Heightmaps" => {
                if let Some(stripped) = strip_final_heightmaps(v) {
                    chunk.extra.insert("Heightmaps", stripped);
                }
            }
            "structures" if is_empty_structures(v) => {}
            _ => {
                chunk.extra.insert((*k).to_string(), v.clone());
            }
        }
    }

    // `ChunkAccess.initializeLightSources` (ChunkAccess): defer sky-source scanning
    // on already-lit (`isLightOn=true`) chunks until the first block/light edit (DM3).
    if !chunk.light_correct {
        chunk.ensure_sky_sources();
    }

    Ok(Some(chunk))
}

fn chunk_missing_heightmap(chunk: &mut Chunk, kind: HeightmapKind) {
    // prime just this kind (Heightmap.primeHeightmaps over the missing set)
    let i = HEIGHTMAP_KINDS.iter().position(|&k| k == kind).unwrap();
    let range = chunk.range;
    let sections = &chunk.sections;
    chunk.heightmaps[i].prime(kind, |x, y, z| {
        Chunk::get_block_in_sections(sections, range, BlockPos { x, y, z })
    });
}

/// The section's two paletted containers plus each container compound's
/// unknown keys (everything besides `palette`/`data`), kept verbatim so a
/// load-mutate-save round trip writes them back into the containers.
fn read_section_palettes(
    section: &Compound,
    pos: ChunkPos,
    y: i32,
) -> Result<(PalettedContainer, PalettedContainer, Compound, Compound), ChunkNbtError> {
    let (states, states_extra) = match section.get_compound("block_states") {
        Some(c) => unpack_container(c, ContainerKind::Blocks, |e| tag_to_block_state(e, pos, y))?,
        None => (PalettedContainer::new(ContainerKind::Blocks, BlockState::AIR.0), Compound::new()),
    };
    let (biomes, biomes_extra) = match section.get_compound("biomes") {
        Some(c) => unpack_container(c, ContainerKind::Biomes, |e| biome_from_nbt(e, pos, y))?,
        None => (PalettedContainer::new(ContainerKind::Biomes, crate::biome_plains()), Compound::new()),
    };
    Ok((states, biomes, states_extra, biomes_extra))
}

fn unpack_container(
    c: &Compound,
    kind: ContainerKind,
    mut value_of: impl FnMut(&Tag) -> Option<u16>,
) -> Result<(PalettedContainer, Compound), ChunkNbtError> {
    let palette_list = c.get_list("palette").map(|l| l.0.as_slice()).unwrap_or(&[]);
    let data = c.get_long_array("data");
    let container = PalettedContainer::unpack(
        kind,
        palette_list,
        data,
        |t| value_of(t),
        match kind {
            ContainerKind::Blocks => BlockState::AIR.0,
            ContainerKind::Biomes => crate::biome_plains(),
        },
        "chunk NBT",
    )?;
    let extra = c
        .iter()
        .filter(|(k, _)| !matches!(*k, "palette" | "data"))
        .map(|(k, v)| ((*k).to_string(), v.clone()))
        .collect::<Compound>();
    Ok((container, extra))
}

/// `block_entities` entries into `chunk.block_entities` (`BlockEntity.loadStatic`,
/// BlockEntity): an entry without a known `id`, or without `x`/`y`/`z`,
/// is skipped. Shared with the streaming reader, which materializes the list
/// (it is small) instead of decoding it field by field.
fn block_entities_from_list(list: &List, chunk: &mut Chunk) {
    let mut skipped = 0usize;
    let mut unknown_ids: Vec<String> = Vec::new();
    for entry in list.0.iter() {
        let Some(c) = as_compound(entry) else {
            skipped += 1;
            continue;
        };
        // Entries without coordinates are skipped as well: `getPosFromTag`
        // (BlockEntity) would default them to 0,0,0, and this port
        // sends every stored entry in the chunk packet.
        let typed = c.get_str("id").is_some_and(|id| {
            mc_data::registry::protocol_id("minecraft:block_entity_type", id).is_some()
        });
        match (typed, c.get_int("x"), c.get_int("y"), c.get_int("z")) {
            (true, Some(x), Some(y), Some(z)) => {
                let pos = BlockPos { x, y, z };
                chunk.block_entities.push((pos, c.clone()));
                chunk.assign_block_entity_id(pos);
            }
            _ => {
                skipped += 1;
                if let Some(id) = c.get_str("id")
                    && unknown_ids.len() < 4
                    && !unknown_ids.iter().any(|u| u.as_str() == id)
                {
                    unknown_ids.push(id.to_string());
                }
            }
        }
    }
    if skipped > 0 {
        tracing::warn!(
            "chunk {}:{}: skipped {skipped} block entit{} without a known type or coordinates{}",
            chunk.pos.x,
            chunk.pos.z,
            if skipped == 1 { "y" } else { "ies" },
            if unknown_ids.is_empty() {
                String::new()
            } else {
                format!(" (ids: {})", unknown_ids.join(", "))
            }
        );
    }
}
fn stream_sections(cur: &mut mc_nbt::Cursor<'_>, chunk: &mut Chunk) -> Result<(), Bail> {
    let (element_id, count) = cur.list_begin()?;
    if count == 0 {
        cur.list_end();
        return Ok(());
    }
    if element_id != 10 {
        // The DOM materializes homogeneous non-compound elements and skips
        // every one (`as_compound` → continue): skipping the payloads is the
        // same outcome with the same validation.
        for _ in 0..count {
            cur.skip(element_id)?;
        }
        cur.list_end();
        return Ok(());
    }

    // Pass 1: each compound's `Y` — `get_byte` keeps the LAST `Y` key,
    // defaulting to 0 when its final occurrence is not a byte — validating
    // the rest like `skip`. The writer emits `Y` last and palette warnings
    // carry `sec_y`, so the section rows must be known before decode. The
    // list depth level stays pushed across the rewind; `list_end` pops it
    // once at the end.
    let first_off = cur.offset();
    let mut ys = Vec::with_capacity(count);
    for _ in 0..count {
        cur.compound_begin()?;
        let mut first_key = true;
        let mut y = 0i8;
        while let Some((id, key)) = cur.next_key()? {
            if first_key && key == b"" {
                // `{"": v}` wrapper (or an odd compound with a literal ""
                // first key): `addAndUnwrap` semantics — the DOM decides.
                return Err(Bail::Shape);
            }
            first_key = false;
            if key == b"Y" {
                if id == 1 {
                    y = cur.i8()?;
                } else {
                    // `get_byte` on a non-byte reads 0.
                    cur.skip(id)?;
                    y = 0;
                }
            } else {
                cur.skip(id)?;
            }
        }
        cur.compound_end();
        ys.push(y);
    }

    // Pass 2: decode each element (rewound to the first payload; the list
    // header and depth push are already consumed).
    cur.seek(first_off);
    for y in ys {
        stream_section_element(cur, chunk, y)?;
    }
    cur.list_end();
    Ok(())
}

/// `SerializableChunkData.write` (SerializableChunkData).
/// The `SavedTick` list under `key` (`SavedTick.codec`: `i` the name, `x`/`y`/`z`, `t` the delay, `p` the priority).
fn read_saved_ticks(tag: &Compound, key: &str, pos: ChunkPos) -> Vec<crate::chunk::SavedTick> {
    let Some(list) = tag.get_list(key) else { return Vec::new() };
    saved_ticks_from_list(list, &format!("chunk {}:{} {key}", pos.x, pos.z))
}

/// `SavedTick.codec` entries of an already-decoded list (`unpackTicks`).
/// Shared with the streaming reader, which materializes tick lists (they are
/// tiny) instead of decoding them field by field. Preserve extension tags on
/// valid entries. Malformed entries cannot run; warn rather than skip silently.
fn saved_ticks_from_list(list: &List, ctx: &str) -> Vec<crate::chunk::SavedTick> {
    let mut malformed = 0usize;
    let mut out = Vec::with_capacity(list.0.len());
    for entry in list.0.iter() {
        let Tag::Compound(t) = entry else {
            malformed += 1;
            continue;
        };
        let Some(tick) = (|| -> Option<crate::chunk::SavedTick> {
            Some(crate::chunk::SavedTick {
                name: t.get_str("i")?.to_string(),
                pos: BlockPos::new(t.get_int("x")?, t.get_int("y")?, t.get_int("z")?),
                delay: t.get_int("t")?,
                priority: t.get_int("p")?,
                extra: if t.len() > 6 {
                    let extra = t.iter().filter(|(k, _)| !matches!(*k, "i" | "x" | "y" | "z" | "t" | "p"))
                        .map(|(k, v)| (k.to_owned(), v.clone())).collect::<Compound>();
                    Some(std::sync::Arc::new(extra))
                } else {
                    None
                },
            })
        })() else {
            malformed += 1;
            continue;
        };
        out.push(tick);
    }
    if malformed > 0 {
        tracing::warn!("{ctx}: discarded {malformed} malformed saved tick entries");
    }
    out
}

/// The tick list under `key` as `SavedTick.codec` writes it; an empty list writes no key.
fn write_saved_ticks(tag: &mut Compound, key: &str, ticks: &[crate::chunk::SavedTick]) {
    if ticks.is_empty() {
        return;
    }
    let entries = ticks
        .iter()
        .map(|t| {
            let mut c = t.extra.as_deref().cloned().unwrap_or_default();
            c.insert("i", Tag::String(t.name.clone()));
            c.put_int("x", t.pos.x);
            c.put_int("y", t.pos.y);
            c.put_int("z", t.pos.z);
            c.put_int("t", t.delay);
            c.put_int("p", t.priority);
            Tag::Compound(c)
        })
        .collect();
    tag.insert(key, Tag::List(List::from_vec(entries)));
}

/// The layer a save writes for one light layer: the live layer when it
/// is writable (`SerializableChunkData` skips `Absent`/`Empty` layers),
/// else the recorded stored layer of a light-only row (see
/// `Chunk::set_orphan_light`), else nothing. A live layer — including a
/// genuine relight — always wins; the record only fills a slot the
/// light engine left without a layer, so an untouched stored border
/// row round-trips instead of vanishing.
fn written_layer<'a>(live: &'a LightData, orphan: Option<&'a LightData>) -> Option<&'a LightData> {
    if !matches!(live, LightData::Absent | LightData::Empty) {
        Some(live)
    } else {
        orphan.filter(|l| !matches!(l, LightData::Absent | LightData::Empty))
    }
}

/// Section Ys of preserved rows outside the modeled light rows
/// (`min_light_section..min_light_section + light.len()`), ascending:
/// rows recorded at decode with no live slot (stored light and/or
/// unknown keys), re-emitted after the modeled rows on save so both
/// writers place them identically.
fn outside_light_rows(chunk: &Chunk) -> Vec<i32> {
    let min = chunk.range.min_light_section();
    let max_excl = min + chunk.light.len() as i32;
    let outside = |y: i32| y < min || y >= max_excl;
    let mut ys: Vec<i32> = Vec::new();
    if let Some(m) = chunk.orphan_lights() {
        ys.extend(m.keys().copied().filter(|y| outside(*y)));
    }
    if let Some(m) = chunk.section_extras() {
        ys.extend(m.keys().copied().filter(|y| outside(*y)));
    }
    ys.sort_unstable();
    ys.dedup();
    ys
}

pub fn chunk_to_nbt(chunk: &Chunk) -> Compound {
    let mut tag = chunk.extra.clone();
    tag.put_int("DataVersion", DATA_VERSION);
    write_saved_ticks(&mut tag, "block_ticks", &chunk.block_ticks);
    write_saved_ticks(&mut tag, "fluid_ticks", &chunk.fluid_ticks);
    if let Some(b) = &chunk.blending {
        tag.insert("blending_data", Tag::Compound(blending_to_nbt(b)));
    }
    tag.put_int("xPos", chunk.pos.x);
    tag.put_int("yPos", chunk.range.min_section());
    tag.put_int("zPos", chunk.pos.z);
    tag.put_long("LastUpdate", chunk.last_update);
    tag.put_long("InhabitedTime", chunk.inhabited_time);
    tag.remove("Status");
    tag.put_str("status", chunk.status.as_str());

    // sections list: one row per light section with content or light.
    let mut sections = List(Vec::new());
    for light_idx in 0..chunk.light.len() {
        let sec_y = chunk.light_section_y(light_idx);
        // Content index for a light row: sec_y - min_section,
        // in range only for content sections (border rows own
        // light only).
        let content_idx = {
            let ms = chunk.range.min_section();
            let sc = chunk.range.section_count() as i32;
            (sec_y >= ms && sec_y < ms + sc).then(|| (sec_y - ms) as usize)
        };
        // Border sections have no content index; mid sections own
        // block/biome data.
        let section = match content_idx {
            Some(i) => chunk.sections.get(i).and_then(|s| s.as_ref()),
            None => None,
        };
        let light = chunk.light_for(light_idx);
        // Light-only rows fall back to their recorded stored layers
        // when the live slot holds none (see `written_layer`).
        let orphan = if content_idx.is_none() { chunk.orphan_light(sec_y) } else { None };
        let sky_layer = written_layer(&light.sky, orphan.map(|o| &o.sky));
        let block_layer = written_layer(&light.block, orphan.map(|o| &o.block));
        let has_light = sky_layer.is_some() || block_layer.is_some();
        // Preserved unknown section keys: the container-only entries
        // (`block_states`/`biomes` sub-compounds) ride on the modeled
        // containers and need a content section to attach to; plain
        // unknown keys keep their row alive on their own.
        let section_extra = chunk.section_extra(sec_y);
        let has_section_extra = section_extra
            .is_some_and(|e| e.iter().any(|(k, _)| !matches!(k, "block_states" | "biomes")));
        if section.is_none() && !has_light && !has_section_extra {
            continue;
        }
        let mut st = Compound::new();
        if let Some(section) = section {
            let (palette, data) = section.states.pack(|v| mc_data::block::block_state_to_tag(BlockState(v)));
            let mut bs = Compound::new();
            // The NBT list writer wraps strings exactly once in a mixed palette.
            bs.insert("palette", Tag::List(List(palette)));
            if let Some(data) = data {
                bs.put_long_array("data", data);
            }
            if let Some(sub) = section_extra.and_then(|e| e.get_compound("block_states")) {
                for (k, v) in sub.iter() {
                    if !matches!(k, "palette" | "data") {
                        bs.insert(k, v.clone());
                    }
                }
            }
            st.insert("block_states", Tag::Compound(bs));

            let (palette, data) = section.biomes.pack(biome_to_nbt);
            let mut bi = Compound::new();
            bi.insert("palette", Tag::List(List(palette)));
            if let Some(data) = data {
                bi.put_long_array("data", data);
            }
            if let Some(sub) = section_extra.and_then(|e| e.get_compound("biomes")) {
                for (k, v) in sub.iter() {
                    if !matches!(k, "palette" | "data") {
                        bi.insert(k, v.clone());
                    }
                }
            }
            st.insert("biomes", Tag::Compound(bi));
        }
        // `SerializableChunkData` skips empty layers (`!isEmpty()`):
        // homogeneous-0 (`Empty`) and absent layers write nothing; material
        // layers (even all-zero `Data`) and `Filled` layers write bytes.
        if let Some(layer) = block_layer {
            let mut buf = Vec::with_capacity(LAYER_BYTES);
            layer.write_bytes(&mut buf);
            st.put_byte_array("BlockLight", buf.iter().map(|&b| b as i8).collect());
        }
        if let Some(layer) = sky_layer {
            let mut buf = Vec::with_capacity(LAYER_BYTES);
            layer.write_bytes(&mut buf);
            st.put_byte_array("SkyLight", buf.iter().map(|&b| b as i8).collect());
        }
        if let Some(extra) = section_extra {
            for (k, v) in extra.iter() {
                if !matches!(k, "Y" | "block_states" | "biomes" | "SkyLight" | "BlockLight") {
                    st.insert(k, v.clone());
                }
            }
        }
        if !st.is_empty() {
            st.put_byte("Y", sec_y as i8);
            sections.0.push(Tag::Compound(st));
        }
    }
    // Preserved rows outside the modeled light rows (recorded light
    // and/or unknown keys, no live slot): emitted after the modeled
    // rows, ascending — the streaming writer does the same.
    for sec_y in outside_light_rows(chunk) {
        let mut st = Compound::new();
        if let Some(orphan) = chunk.orphan_light(sec_y) {
            if let Some(layer) = written_layer(&orphan.block, None) {
                let mut buf = Vec::with_capacity(LAYER_BYTES);
                layer.write_bytes(&mut buf);
                st.put_byte_array("BlockLight", buf.iter().map(|&b| b as i8).collect());
            }
            if let Some(layer) = written_layer(&orphan.sky, None) {
                let mut buf = Vec::with_capacity(LAYER_BYTES);
                layer.write_bytes(&mut buf);
                st.put_byte_array("SkyLight", buf.iter().map(|&b| b as i8).collect());
            }
        }
        if let Some(extra) = chunk.section_extra(sec_y) {
            for (k, v) in extra.iter() {
                if !matches!(k, "Y" | "block_states" | "biomes" | "SkyLight" | "BlockLight") {
                    st.insert(k, v.clone());
                }
            }
        }
        if !st.is_empty() {
            st.put_byte("Y", sec_y as i8);
            sections.0.push(Tag::Compound(st));
        }
    }
    tag.insert("sections", Tag::List(sections));

    if chunk.light_correct {
        tag.put_byte("isLightOn", 1);
    }

    let mut bes = List(Vec::new());
    // `BlockEntity.saveWithFullMetadata` (BlockEntity) writes the
    // position into every saved compound (`saveMetadata`), whatever the in-memory
    // tag holds; the loader skips entries that lack one.
    for (pos, nbt) in &chunk.block_entities {
        let mut stored = nbt.clone();
        stored.insert("x", Tag::Int(pos.x));
        stored.insert("y", Tag::Int(pos.y));
        stored.insert("z", Tag::Int(pos.z));
        bes.0.push(Tag::Compound(stored));
    }
    tag.insert("block_entities", Tag::List(bes));

    // `SerializableChunkData.packOffsets` (SerializableChunkData):
    // one list per section, empty when the section holds no marks.
    let post_processing = (0..chunk.range.section_count())
        .map(|section| {
            Tag::List(List::from_vec(
                chunk
                    .post_processing_section(section)
                    .iter()
                    .map(|p| Tag::Short(*p as i16))
                    .collect(),
            ))
        })
        .collect();
    tag.insert("PostProcessing", Tag::List(List::from_vec(post_processing)));

    // Heightmaps — our computed maps win over any preserved WG entries.
    {
        let mut hm = match tag.get("Heightmaps") {
            Some(Tag::Compound(c)) => c.clone(),
            _ => Compound::new(),
        };
        for (&kind, map) in HEIGHTMAP_KINDS.iter().zip(chunk.heightmaps.iter()) {
            let longs: Vec<i64> = map.raw().iter().map(|&l| l as i64).collect();
            hm.put_long_array(kind.nbt_key(), longs);
        }
        tag.insert("Heightmaps", Tag::Compound(hm));
    }

    if !tag.contains_key("structures") {
        // Vanilla writes a {starts:{}, References:{}} skeleton.
        let mut structures = Compound::new();
        structures.insert("starts", Tag::Compound(Compound::new()));
        structures.insert("References", Tag::Compound(Compound::new()));
        tag.insert("structures", Tag::Compound(structures));
    }
    tag
}


// ---------------------------------------------------------------------------
// Streaming chunk writer — DOM-free encode producing byte-for-byte identical
// named NBT to `mc_nbt::write_named("", &chunk_to_nbt(chunk), out)`.
// ---------------------------------------------------------------------------

struct EncodedBlockState {
    is_compound: bool,
    /// When `!is_compound`: `u16_be(len) + mutf8` string payload.
    /// When `is_compound`: full compound payload including trailing `0x00`.
    bytes: Box<[u8]>,
}

fn block_state_nbt_cache() -> &'static [std::sync::OnceLock<EncodedBlockState>] {
    static CACHE: std::sync::OnceLock<Box<[std::sync::OnceLock<EncodedBlockState>]>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        let state_count = mc_data::block::state_count();
        let mut v = Vec::with_capacity(state_count);
        for _ in 0..state_count {
            v.push(std::sync::OnceLock::new());
        }
        v.into_boxed_slice()
    })
}

#[inline]
fn encoded_block_state(id: u16) -> &'static EncodedBlockState {
    let cache = block_state_nbt_cache();
    let idx = (id as usize).min(cache.len().saturating_sub(1));
    cache[idx].get_or_init(|| {
        let tag = mc_data::block::block_state_to_tag(BlockState(id));
        let mut buf = Vec::with_capacity(64);
        let is_compound = matches!(tag, Tag::Compound(_));
        mc_nbt::binary::write_tag_payload(&tag, &mut buf)
            .expect("block state tag encode cannot fail");
        EncodedBlockState { is_compound, bytes: buf.into_boxed_slice() }
    })
}

#[inline]
fn write_ascii_key(out: &mut Vec<u8>, tag_id: u8, key: &str) {
    out.push(tag_id);
    out.extend_from_slice(&(key.len() as u16).to_be_bytes());
    out.extend_from_slice(key.as_bytes());
}

#[inline]
fn write_ascii_str_payload(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u16).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
}

#[inline]
fn write_u64s_be_payload(out: &mut Vec<u8>, longs: &[u64]) {
    out.extend_from_slice(&(longs.len() as i32).to_be_bytes());
    if longs.is_empty() {
        return;
    }
    let start = out.len();
    out.reserve(longs.len() * 8);
    // SAFETY: `reserve(longs.len() * 8)` ensures sufficient capacity for writing
    // `longs.len()` big-endian `u64` values via unaligned writes.
    unsafe {
        let dst = out.as_mut_ptr().add(start).cast::<u64>();
        for (i, &l) in longs.iter().enumerate() {
            dst.add(i).write_unaligned(l.to_be());
        }
        out.set_len(start + longs.len() * 8);
    }
}

fn write_saved_ticks_stream(
    out: &mut Vec<u8>,
    key: &str,
    ticks: &[crate::chunk::SavedTick],
) -> Result<(), mc_nbt::Error> {
    if ticks.is_empty() {
        return Ok(());
    }
    write_ascii_key(out, mc_nbt::tag_id::LIST, key);
    out.push(mc_nbt::tag_id::COMPOUND);
    out.extend_from_slice(&(ticks.len() as i32).to_be_bytes());
    for t in ticks {
        if let Some(extra) = &t.extra {
            for (key, value) in extra.iter() {
                out.push(value.id());
                mc_nbt::mutf8::write_utf(out, key)?;
                mc_nbt::binary::write_tag_payload(value, out)?;
            }
        }
        write_ascii_key(out, mc_nbt::tag_id::STRING, "i");
        mc_nbt::mutf8::write_utf(out, &t.name)?;
        write_ascii_key(out, mc_nbt::tag_id::INT, "x");
        out.extend_from_slice(&t.pos.x.to_be_bytes());
        write_ascii_key(out, mc_nbt::tag_id::INT, "y");
        out.extend_from_slice(&t.pos.y.to_be_bytes());
        write_ascii_key(out, mc_nbt::tag_id::INT, "z");
        out.extend_from_slice(&t.pos.z.to_be_bytes());
        write_ascii_key(out, mc_nbt::tag_id::INT, "t");
        out.extend_from_slice(&t.delay.to_be_bytes());
        write_ascii_key(out, mc_nbt::tag_id::INT, "p");
        out.extend_from_slice(&t.priority.to_be_bytes());
        out.push(mc_nbt::tag_id::END);
    }
    Ok(())
}

fn write_blending_stream(out: &mut Vec<u8>, b: &BlendingPacked) -> Result<(), mc_nbt::Error> {
    write_ascii_key(out, mc_nbt::tag_id::COMPOUND, "blending_data");
    write_ascii_key(out, mc_nbt::tag_id::INT, "min_section");
    out.extend_from_slice(&b.min_section.to_be_bytes());
    write_ascii_key(out, mc_nbt::tag_id::INT, "max_section");
    out.extend_from_slice(&b.max_section.to_be_bytes());
    if let Some(heights) = &b.heights {
        write_ascii_key(out, mc_nbt::tag_id::LIST, "heights");
        if heights.is_empty() {
            out.push(mc_nbt::tag_id::END);
            out.extend_from_slice(&0i32.to_be_bytes());
        } else {
            out.push(mc_nbt::tag_id::FLOAT);
            out.extend_from_slice(&(heights.len() as i32).to_be_bytes());
            for &h in heights {
                out.extend_from_slice(&h.to_bits().to_be_bytes());
            }
        }
    }
    // Preserved unknown keys, after the modeled fields — the same order
    // `blending_to_nbt` emits, so DOM and streaming bytes stay identical.
    for (k, v) in b.extra.iter() {
        if matches!(k, "min_section" | "max_section" | "heights") {
            continue;
        }
        out.push(v.id());
        if v.id() != 0 {
            mc_nbt::mutf8::write_utf(out, k)?;
            mc_nbt::binary::write_tag_payload(v, out)?;
        }
    }
    out.push(mc_nbt::tag_id::END);
    Ok(())
}

/// Write preserved unknown entries (verbatim tags) into the compound being
/// streamed, skipping the modeled `skip` keys — the streaming twin of the
/// DOM merges in `chunk_to_nbt`, in the same order, so both writers emit
/// byte-identical section rows.
fn write_preserved_entries(
    out: &mut Vec<u8>,
    entries: &Compound,
    skip: &[&str],
) -> Result<(), mc_nbt::Error> {
    for (k, v) in entries.iter() {
        if skip.contains(&k) {
            continue;
        }
        out.push(v.id());
        if v.id() != 0 {
            mc_nbt::mutf8::write_utf(out, k)?;
            mc_nbt::binary::write_tag_payload(v, out)?;
        }
    }
    Ok(())
}

fn write_sections_stream(
    chunk: &Chunk,
    out: &mut Vec<u8>,
    pack: &mut crate::container::PackScratch,
) -> Result<(), mc_nbt::Error> {
    write_ascii_key(out, mc_nbt::tag_id::LIST, "sections");
    let list_hdr_pos = out.len();
    out.extend_from_slice(&[mc_nbt::tag_id::COMPOUND, 0, 0, 0, 0]);
    let mut written_sections: i32 = 0;

    let ms = chunk.range.min_section();
    let sc = chunk.range.section_count() as i32;

    for light_idx in 0..chunk.light.len() {
        let sec_y = chunk.light_section_y(light_idx);
        let content_idx = (sec_y >= ms && sec_y < ms + sc).then(|| (sec_y - ms) as usize);
        let section = match content_idx {
            Some(i) => chunk.sections.get(i).and_then(|s| s.as_ref()),
            None => None,
        };
        let light = chunk.light_for(light_idx);
        // Light-only rows fall back to their recorded stored layers
        // when the live slot holds none (see `written_layer`).
        let orphan = if content_idx.is_none() { chunk.orphan_light(sec_y) } else { None };
        let block_layer = written_layer(&light.block, orphan.map(|o| &o.block));
        let sky_layer = written_layer(&light.sky, orphan.map(|o| &o.sky));
        let has_block_light = block_layer.is_some();
        let has_sky_light = sky_layer.is_some();
        // Mirrors `chunk_to_nbt`: plain unknown section keys keep their
        // row alive; container-only unknown keys ride the modeled
        // containers below and do not.
        let section_extra = chunk.section_extra(sec_y);
        let has_section_extra = section_extra
            .is_some_and(|e| e.iter().any(|(k, _)| !matches!(k, "block_states" | "biomes")));
        if section.is_none() && !has_block_light && !has_sky_light && !has_section_extra {
            continue;
        }
        written_sections += 1;

        if let Some(section) = section {
            write_ascii_key(out, mc_nbt::tag_id::COMPOUND, "block_states");
            section.states.pack_raw(pack);
            write_ascii_key(out, mc_nbt::tag_id::LIST, "palette");
            let has_compound = pack.palette.iter().any(|&id| encoded_block_state(id).is_compound);
            if pack.palette.is_empty() {
                out.push(mc_nbt::tag_id::END);
                out.extend_from_slice(&0i32.to_be_bytes());
            } else if !has_compound {
                out.push(mc_nbt::tag_id::STRING);
                out.extend_from_slice(&(pack.palette.len() as i32).to_be_bytes());
                for &id in &pack.palette {
                    out.extend_from_slice(&encoded_block_state(id).bytes);
                }
            } else {
                out.push(mc_nbt::tag_id::COMPOUND);
                out.extend_from_slice(&(pack.palette.len() as i32).to_be_bytes());
                for &id in &pack.palette {
                    let enc = encoded_block_state(id);
                    if enc.is_compound {
                        out.extend_from_slice(&enc.bytes);
                    } else {
                        // Mixed NBT lists use one {"": id} wrapper. A second
                        // wrapper makes Vanilla replace the block with air.
                        out.extend_from_slice(&[mc_nbt::tag_id::STRING, 0, 0]);
                        out.extend_from_slice(&enc.bytes);
                        out.push(mc_nbt::tag_id::END);
                    }
                }
            }
            if !pack.longs.is_empty() {
                write_ascii_key(out, mc_nbt::tag_id::LONG_ARRAY, "data");
                write_u64s_be_payload(out, &pack.longs);
            }
            if let Some(sub) = section_extra.and_then(|e| e.get_compound("block_states")) {
                write_preserved_entries(out, sub, &["palette", "data"])?;
            }
            out.push(mc_nbt::tag_id::END);

            write_ascii_key(out, mc_nbt::tag_id::COMPOUND, "biomes");
            section.biomes.pack_raw(pack);
            write_ascii_key(out, mc_nbt::tag_id::LIST, "palette");
            if pack.palette.is_empty() {
                out.push(mc_nbt::tag_id::END);
                out.extend_from_slice(&0i32.to_be_bytes());
            } else {
                out.push(mc_nbt::tag_id::STRING);
                out.extend_from_slice(&(pack.palette.len() as i32).to_be_bytes());
                for &id in &pack.palette {
                    let name = biome_name(id).unwrap_or("minecraft:plains");
                    if name.is_ascii() {
                        write_ascii_str_payload(out, name);
                    } else {
                        mc_nbt::mutf8::write_utf(out, name)?;
                    }
                }
            }
            if !pack.longs.is_empty() {
                write_ascii_key(out, mc_nbt::tag_id::LONG_ARRAY, "data");
                write_u64s_be_payload(out, &pack.longs);
            }
            if let Some(sub) = section_extra.and_then(|e| e.get_compound("biomes")) {
                write_preserved_entries(out, sub, &["palette", "data"])?;
            }
            out.push(mc_nbt::tag_id::END);
        }

        if let Some(layer) = block_layer {
            write_ascii_key(out, mc_nbt::tag_id::BYTE_ARRAY, "BlockLight");
            out.extend_from_slice(&(LAYER_BYTES as i32).to_be_bytes());
            layer.write_bytes(out);
        }
        if let Some(layer) = sky_layer {
            write_ascii_key(out, mc_nbt::tag_id::BYTE_ARRAY, "SkyLight");
            out.extend_from_slice(&(LAYER_BYTES as i32).to_be_bytes());
            layer.write_bytes(out);
        }

        if let Some(extra) = section_extra {
            write_preserved_entries(
                out,
                extra,
                &["Y", "block_states", "biomes", "SkyLight", "BlockLight"],
            )?;
        }

        write_ascii_key(out, mc_nbt::tag_id::BYTE, "Y");
        out.push(sec_y as i8 as u8);
        out.push(mc_nbt::tag_id::END);
    }

    // Preserved rows outside the modeled light rows, after the modeled
    // rows and ascending — matching the DOM writer.
    for sec_y in outside_light_rows(chunk) {
        let orphan = chunk.orphan_light(sec_y);
        let block_layer = orphan.and_then(|o| written_layer(&o.block, None));
        let sky_layer = orphan.and_then(|o| written_layer(&o.sky, None));
        let extra = chunk.section_extra(sec_y);
        let has_extra = extra.is_some_and(|e| {
            e.iter().any(|(k, _)| !matches!(k, "Y" | "block_states" | "biomes" | "SkyLight" | "BlockLight"))
        });
        if block_layer.is_none() && sky_layer.is_none() && !has_extra {
            continue;
        }
        written_sections += 1;
        if let Some(layer) = block_layer {
            write_ascii_key(out, mc_nbt::tag_id::BYTE_ARRAY, "BlockLight");
            out.extend_from_slice(&(LAYER_BYTES as i32).to_be_bytes());
            layer.write_bytes(out);
        }
        if let Some(layer) = sky_layer {
            write_ascii_key(out, mc_nbt::tag_id::BYTE_ARRAY, "SkyLight");
            out.extend_from_slice(&(LAYER_BYTES as i32).to_be_bytes());
            layer.write_bytes(out);
        }
        if let Some(extra) = extra {
            write_preserved_entries(
                out,
                extra,
                &["Y", "block_states", "biomes", "SkyLight", "BlockLight"],
            )?;
        }
        write_ascii_key(out, mc_nbt::tag_id::BYTE, "Y");
        out.push(sec_y as i8 as u8);
        out.push(mc_nbt::tag_id::END);
    }

    if written_sections == 0 {
        out[list_hdr_pos] = mc_nbt::tag_id::END;
    } else {
        out[list_hdr_pos + 1..list_hdr_pos + 5].copy_from_slice(&written_sections.to_be_bytes());
    }
    Ok(())
}

fn write_block_entities_stream(chunk: &Chunk, out: &mut Vec<u8>) -> Result<(), mc_nbt::Error> {
    write_ascii_key(out, mc_nbt::tag_id::LIST, "block_entities");
    if chunk.block_entities.is_empty() {
        out.push(mc_nbt::tag_id::END);
        out.extend_from_slice(&0i32.to_be_bytes());
        return Ok(());
    }
    out.push(mc_nbt::tag_id::COMPOUND);
    out.extend_from_slice(&(chunk.block_entities.len() as i32).to_be_bytes());
    for (pos, nbt) in &chunk.block_entities {
        let mut saw_x = false;
        let mut saw_y = false;
        let mut saw_z = false;
        for (k, v) in nbt.iter() {
            match k {
                "x" => {
                    saw_x = true;
                    write_ascii_key(out, mc_nbt::tag_id::INT, "x");
                    out.extend_from_slice(&pos.x.to_be_bytes());
                }
                "y" => {
                    saw_y = true;
                    write_ascii_key(out, mc_nbt::tag_id::INT, "y");
                    out.extend_from_slice(&pos.y.to_be_bytes());
                }
                "z" => {
                    saw_z = true;
                    write_ascii_key(out, mc_nbt::tag_id::INT, "z");
                    out.extend_from_slice(&pos.z.to_be_bytes());
                }
                _ => {
                    out.push(v.id());
                    if v.id() != 0 {
                        mc_nbt::mutf8::write_utf(out, k)?;
                        mc_nbt::binary::write_tag_payload(v, out)?;
                    }
                }
            }
        }
        if !saw_x {
            write_ascii_key(out, mc_nbt::tag_id::INT, "x");
            out.extend_from_slice(&pos.x.to_be_bytes());
        }
        if !saw_y {
            write_ascii_key(out, mc_nbt::tag_id::INT, "y");
            out.extend_from_slice(&pos.y.to_be_bytes());
        }
        if !saw_z {
            write_ascii_key(out, mc_nbt::tag_id::INT, "z");
            out.extend_from_slice(&pos.z.to_be_bytes());
        }
        out.push(mc_nbt::tag_id::END);
    }
    Ok(())
}

fn write_post_processing_stream(chunk: &Chunk, out: &mut Vec<u8>) {
    write_ascii_key(out, mc_nbt::tag_id::LIST, "PostProcessing");
    let n = chunk.range.section_count();
    if n == 0 {
        out.push(mc_nbt::tag_id::END);
        out.extend_from_slice(&0i32.to_be_bytes());
        return;
    }
    out.push(mc_nbt::tag_id::LIST);
    out.extend_from_slice(&(n as i32).to_be_bytes());
    for section in 0..n {
        let marks = chunk.post_processing_section(section);
        if marks.is_empty() {
            out.push(mc_nbt::tag_id::END);
            out.extend_from_slice(&0i32.to_be_bytes());
        } else {
            out.push(mc_nbt::tag_id::SHORT);
            out.extend_from_slice(&(marks.len() as i32).to_be_bytes());
            for &p in marks {
                out.extend_from_slice(&(p as i16).to_be_bytes());
            }
        }
    }
}

fn write_heightmaps_stream(chunk: &Chunk, out: &mut Vec<u8>) -> Result<(), mc_nbt::Error> {
    write_ascii_key(out, mc_nbt::tag_id::COMPOUND, "Heightmaps");
    let mut emitted_mask: u8 = 0;
    if let Some(Tag::Compound(existing)) = chunk.extra.get("Heightmaps") {
        for (k, v) in existing.iter() {
            if let Some(idx) = HEIGHTMAP_KINDS.iter().position(|kind| kind.nbt_key() == k) {
                emitted_mask |= 1 << idx;
                write_ascii_key(out, mc_nbt::tag_id::LONG_ARRAY, k);
                write_u64s_be_payload(out, chunk.heightmaps[idx].raw());
            } else {
                out.push(v.id());
                if v.id() != 0 {
                    mc_nbt::mutf8::write_utf(out, k)?;
                    mc_nbt::binary::write_tag_payload(v, out)?;
                }
            }
        }
    }
    for (idx, (&kind, map)) in HEIGHTMAP_KINDS.iter().zip(chunk.heightmaps.iter()).enumerate() {
        if (emitted_mask & (1 << idx)) == 0 {
            write_ascii_key(out, mc_nbt::tag_id::LONG_ARRAY, kind.nbt_key());
            write_u64s_be_payload(out, map.raw());
        }
    }
    out.push(mc_nbt::tag_id::END);
    Ok(())
}

fn write_empty_structures_stream(out: &mut Vec<u8>) {
    write_ascii_key(out, mc_nbt::tag_id::COMPOUND, "structures");
    write_ascii_key(out, mc_nbt::tag_id::COMPOUND, "starts");
    out.push(mc_nbt::tag_id::END);
    write_ascii_key(out, mc_nbt::tag_id::COMPOUND, "References");
    out.push(mc_nbt::tag_id::END);
    out.push(mc_nbt::tag_id::END);
}

#[derive(Default)]
struct ChunkWriteScratch {
    pack: crate::container::PackScratch,
}

thread_local! {
    static CHUNK_WRITE_SCRATCH: std::cell::RefCell<ChunkWriteScratch> =
        std::cell::RefCell::new(ChunkWriteScratch::default());
}

/// Serialize `chunk` directly to named-root NBT bytes into `out` (appended after
/// clearing `out`) without building an intermediate [`Compound`] DOM tree.
/// Output bytes are bit-for-bit identical to `mc_nbt::write_named("", &chunk_to_nbt(chunk), out)`.
pub fn write_chunk_nbt_bytes(chunk: &Chunk, out: &mut Vec<u8>) -> Result<(), mc_nbt::Error> {
    write_chunk_nbt_bytes_with_ticks(chunk, &chunk.block_ticks, &chunk.fluid_ticks, out)
}

/// Like [`write_chunk_nbt_bytes`], overriding the emitted `block_ticks` and
/// `fluid_ticks` slices without cloning `chunk` (used by Tier 2 hot-restart).
pub fn write_chunk_nbt_bytes_with_ticks(
    chunk: &Chunk,
    block_ticks: &[crate::chunk::SavedTick],
    fluid_ticks: &[crate::chunk::SavedTick],
    out: &mut Vec<u8>,
) -> Result<(), mc_nbt::Error> {
    out.clear();
    out.extend_from_slice(&[mc_nbt::tag_id::COMPOUND, 0, 0]);

    CHUNK_WRITE_SCRATCH.with(|cell| -> Result<(), mc_nbt::Error> {
        let mut scratch = cell.borrow_mut();
        let pack = &mut scratch.pack;

        const F_DATA_VERSION: u32 = 1 << 0;
        const F_BLOCK_TICKS: u32 = 1 << 1;
        const F_FLUID_TICKS: u32 = 1 << 2;
        const F_BLENDING: u32 = 1 << 3;
        const F_XPOS: u32 = 1 << 4;
        const F_YPOS: u32 = 1 << 5;
        const F_ZPOS: u32 = 1 << 6;
        const F_LAST_UPDATE: u32 = 1 << 7;
        const F_INHABITED: u32 = 1 << 8;
        const F_STATUS: u32 = 1 << 9;
        const F_SECTIONS: u32 = 1 << 10;
        const F_IS_LIGHT_ON: u32 = 1 << 11;
        const F_BLOCK_ENTITIES: u32 = 1 << 12;
        const F_POST_PROC: u32 = 1 << 13;
        const F_HEIGHTMAPS: u32 = 1 << 14;
        const F_STRUCTURES: u32 = 1 << 15;

        let mut emitted: u32 = 0;

        for (k, v) in chunk.extra.iter() {
            match k {
                "DataVersion" => {
                    emitted |= F_DATA_VERSION;
                    write_ascii_key(out, mc_nbt::tag_id::INT, "DataVersion");
                    out.extend_from_slice(&DATA_VERSION.to_be_bytes());
                }
                "block_ticks" if !block_ticks.is_empty() => {
                    emitted |= F_BLOCK_TICKS;
                    write_saved_ticks_stream(out, "block_ticks", block_ticks)?;
                }
                "fluid_ticks" if !fluid_ticks.is_empty() => {
                    emitted |= F_FLUID_TICKS;
                    write_saved_ticks_stream(out, "fluid_ticks", fluid_ticks)?;
                }
                "blending_data" if chunk.blending.is_some() => {
                    emitted |= F_BLENDING;
                    if let Some(b) = &chunk.blending {
                        write_blending_stream(out, b)?;
                    }
                }
                "xPos" => {
                    emitted |= F_XPOS;
                    write_ascii_key(out, mc_nbt::tag_id::INT, "xPos");
                    out.extend_from_slice(&chunk.pos.x.to_be_bytes());
                }
                "yPos" => {
                    emitted |= F_YPOS;
                    write_ascii_key(out, mc_nbt::tag_id::INT, "yPos");
                    out.extend_from_slice(&chunk.range.min_section().to_be_bytes());
                }
                "zPos" => {
                    emitted |= F_ZPOS;
                    write_ascii_key(out, mc_nbt::tag_id::INT, "zPos");
                    out.extend_from_slice(&chunk.pos.z.to_be_bytes());
                }
                "LastUpdate" => {
                    emitted |= F_LAST_UPDATE;
                    write_ascii_key(out, mc_nbt::tag_id::LONG, "LastUpdate");
                    out.extend_from_slice(&chunk.last_update.to_be_bytes());
                }
                "InhabitedTime" => {
                    emitted |= F_INHABITED;
                    write_ascii_key(out, mc_nbt::tag_id::LONG, "InhabitedTime");
                    out.extend_from_slice(&chunk.inhabited_time.to_be_bytes());
                }
                "Status" => continue,
                "status" => {
                    emitted |= F_STATUS;
                    write_ascii_key(out, mc_nbt::tag_id::STRING, "status");
                    write_ascii_str_payload(out, chunk.status.as_str());
                }
                "sections" => {
                    emitted |= F_SECTIONS;
                    write_sections_stream(chunk, out, pack)?;
                }
                "isLightOn" if chunk.light_correct => {
                    emitted |= F_IS_LIGHT_ON;
                    write_ascii_key(out, mc_nbt::tag_id::BYTE, "isLightOn");
                    out.push(1);
                }
                "block_entities" => {
                    emitted |= F_BLOCK_ENTITIES;
                    write_block_entities_stream(chunk, out)?;
                }
                "PostProcessing" => {
                    emitted |= F_POST_PROC;
                    write_post_processing_stream(chunk, out);
                }
                "Heightmaps" => {
                    emitted |= F_HEIGHTMAPS;
                    write_heightmaps_stream(chunk, out)?;
                }
                "structures" => {
                    emitted |= F_STRUCTURES;
                    out.push(v.id());
                    if v.id() != 0 {
                        mc_nbt::mutf8::write_utf(out, k)?;
                        mc_nbt::binary::write_tag_payload(v, out)?;
                    }
                }
                _ => {
                    out.push(v.id());
                    if v.id() != 0 {
                        mc_nbt::mutf8::write_utf(out, k)?;
                        mc_nbt::binary::write_tag_payload(v, out)?;
                    }
                }
            }
        }

        if (emitted & F_DATA_VERSION) == 0 {
            write_ascii_key(out, mc_nbt::tag_id::INT, "DataVersion");
            out.extend_from_slice(&DATA_VERSION.to_be_bytes());
        }
        if (emitted & F_BLOCK_TICKS) == 0 && !block_ticks.is_empty() {
            write_saved_ticks_stream(out, "block_ticks", block_ticks)?;
        }
        if (emitted & F_FLUID_TICKS) == 0 && !fluid_ticks.is_empty() {
            write_saved_ticks_stream(out, "fluid_ticks", fluid_ticks)?;
        }
        if (emitted & F_BLENDING) == 0 {
            if let Some(b) = &chunk.blending {
                write_blending_stream(out, b)?;
            }
        }
        if (emitted & F_XPOS) == 0 {
            write_ascii_key(out, mc_nbt::tag_id::INT, "xPos");
            out.extend_from_slice(&chunk.pos.x.to_be_bytes());
        }
        if (emitted & F_YPOS) == 0 {
            write_ascii_key(out, mc_nbt::tag_id::INT, "yPos");
            out.extend_from_slice(&chunk.range.min_section().to_be_bytes());
        }
        if (emitted & F_ZPOS) == 0 {
            write_ascii_key(out, mc_nbt::tag_id::INT, "zPos");
            out.extend_from_slice(&chunk.pos.z.to_be_bytes());
        }
        if (emitted & F_LAST_UPDATE) == 0 {
            write_ascii_key(out, mc_nbt::tag_id::LONG, "LastUpdate");
            out.extend_from_slice(&chunk.last_update.to_be_bytes());
        }
        if (emitted & F_INHABITED) == 0 {
            write_ascii_key(out, mc_nbt::tag_id::LONG, "InhabitedTime");
            out.extend_from_slice(&chunk.inhabited_time.to_be_bytes());
        }
        if (emitted & F_STATUS) == 0 {
            write_ascii_key(out, mc_nbt::tag_id::STRING, "status");
            write_ascii_str_payload(out, chunk.status.as_str());
        }
        if (emitted & F_SECTIONS) == 0 {
            write_sections_stream(chunk, out, pack)?;
        }
        if (emitted & F_IS_LIGHT_ON) == 0 && chunk.light_correct {
            write_ascii_key(out, mc_nbt::tag_id::BYTE, "isLightOn");
            out.push(1);
        }
        if (emitted & F_BLOCK_ENTITIES) == 0 {
            write_block_entities_stream(chunk, out)?;
        }
        if (emitted & F_POST_PROC) == 0 {
            write_post_processing_stream(chunk, out);
        }
        if (emitted & F_HEIGHTMAPS) == 0 {
            write_heightmaps_stream(chunk, out)?;
        }
        if (emitted & F_STRUCTURES) == 0 {
            write_empty_structures_stream(out);
        }

        out.push(mc_nbt::tag_id::END);
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// Streaming chunk reader — DOM-free decode for current-DataVersion chunks
// (`SerializableChunkData.parse` byte-for-byte on the canonical shape).
// ---------------------------------------------------------------------------

/// Error of [`chunk_from_nbt_bytes`]: the NBT parse failure of the DOM
/// decoder (`read_named`) or the conversion failure of [`chunk_from_nbt`].
/// Streaming decode failures never surface directly — they re-run through
/// the DOM path so the error text the caller reports is always the DOM's.
#[derive(Debug, thiserror::Error)]
pub enum ChunkDecodeError {
    #[error("{0}")]
    Nbt(#[from] mc_nbt::Error),
    #[error("{0}")]
    Conv(#[from] ChunkNbtError),
}

/// Decode a chunk's decompressed NBT payload (`SerializableChunkData.parse`
/// on the document bytes). For the canonical current-`DataVersion` shape a
/// streaming cursor decodes straight into `Chunk` without building the tag
/// DOM; anything else — an older `DataVersion` (which `datafix_chunk_in`
/// must rewrite), a repeated or wrongly-typed modeled field, or a decode
/// error — falls back to `read_named` + [`chunk_from_nbt`], so the result is
/// always the DOM decoder's, bit for bit.
pub fn chunk_from_nbt_bytes(bytes: &[u8], range: HeightRange) -> Result<Option<Chunk>, ChunkDecodeError> {
    chunk_from_nbt_bytes_path(bytes, range).0
}

/// [`chunk_from_nbt_bytes`] plus whether the fast path produced the `Chunk`
/// (`false` = the DOM fallback ran). Test-only: measures that real region
/// data actually exercises the streaming reader.
#[doc(hidden)]
pub fn chunk_from_nbt_bytes_path(
    bytes: &[u8],
    range: HeightRange,
) -> (Result<Option<Chunk>, ChunkDecodeError>, bool) {
    match stream_chunk(bytes, range) {
        Ok(StreamOut::Chunk(c)) => return (Ok(Some(c)), true),
        Ok(StreamOut::Missing) => return (Ok(None), true),
        Err(bail) => {
            let detail = match &bail {
                Bail::Nbt(e) => format!("nbt: {e}"),
                Bail::DataFix => "datafix".to_string(),
                Bail::Shape => "shape".to_string(),
                Bail::Conv => "conv".to_string(),
            };
            tracing::trace!("chunk NBT: streaming decode bailed to DOM ({detail})");
        }
    }
    // Any streaming failure — a parse error, a non-canonical shape, an old
    // DataVersion — decodes again through the DOM path, which reproduces the
    // exact Ok/Err of `read_named` + `chunk_from_nbt`.
    let dom_result = (|| {
        let (_name, tag) = mc_nbt::read_named(bytes)?;
        Ok(chunk_from_nbt(&tag, range)?)
    })();
    (dom_result, false)
}

/// Why the streaming reader hands the payload to the DOM path. Distinct
/// variants only for debugging; every one re-runs `read_named` +
/// `chunk_from_nbt`.
#[derive(Debug)]
enum Bail {
    /// `DataVersion` present and older than [`DATA_VERSION`] — `datafix_chunk_in`
    /// can rewrite the tag, which only the DOM path models.
    DataFix,
    /// A modeled field appears twice, or a list/palette element has a shape
    /// the streaming reader does not model (`{"": v}` wrappers, unexpected
    /// element ids). `Compound`'s last-wins semantics on a duplicated
    /// list-typed field are left to the DOM.
    Shape,
    /// A byte-level NBT error. The DOM reader hits the same malformed input
    /// and returns the same error.
    Nbt(mc_nbt::Error),
    /// A `PalettedContainer::unpack` failure. The DOM decode hits the same
    /// `ContainerError` and returns it through `ChunkNbtError`.
    Conv,
}

impl From<mc_nbt::Error> for Bail {
    fn from(e: mc_nbt::Error) -> Self {
        Bail::Nbt(e)
    }
}

impl From<crate::container::ContainerError> for Bail {
    fn from(_: crate::container::ContainerError) -> Self {
        Bail::Conv
    }
}

enum StreamOut {
    /// A decoded `Chunk` (`Ok(Some(_))`).
    Chunk(Chunk),
    /// Empty/missing `Status` — `Ok(None)`, like `SerializableChunkData.parse`
    /// returning null.
    Missing,
}

/// The streaming decode. Reads the root compound in file order and builds
/// the `Chunk` [`chunk_from_nbt`] builds for the canonical shape. See each
/// arm for how a non-canonical input either replicates the DOM's tolerance
/// (skip + default) or bails to it.
fn stream_chunk(bytes: &[u8], range: HeightRange) -> Result<StreamOut, Bail> {
    let mut cur = mc_nbt::Cursor::new(bytes);
    cur.begin_root()?;

    let mut status = String::new();
    let mut chunk = Chunk::new(ChunkPos::new(0, 0), range);
    // `Heightmaps` is read for the four final kinds AND preserved whole in
    // `chunk.extra`, so it is materialized once into `extra` at its file
    // position (the DOM's iteration order) and decoded from there.
    let mut heightmaps_present = false;
    let mut hm_seen = [false; HEIGHTMAP_KINDS.len()];
    // Modeled-key bitset: the DOM's `Compound` keeps the LAST occurrence of
    // a key, so every modeled key may be consumed once; a repeat of any wire
    // type bails to the DOM. (`yPos` is exempt: `chunk_from_nbt` never reads it.)
    let mut seen: u16 = 0;
    const DATA_VERSION_B: u16 = 1 << 0;
    const X_POS_B: u16 = 1 << 1;
    const Z_POS_B: u16 = 1 << 2;
    const LAST_UPDATE_B: u16 = 1 << 3;
    const INHABITED_B: u16 = 1 << 4;
    const STATUS_B: u16 = 1 << 5;
    const IS_LIGHT_ON_B: u16 = 1 << 6;
    const SECTIONS_B: u16 = 1 << 7;
    const BLOCK_ENTITIES_B: u16 = 1 << 8;
    const POST_PROCESSING_B: u16 = 1 << 9;
    const BLOCK_TICKS_B: u16 = 1 << 10;
    const FLUID_TICKS_B: u16 = 1 << 11;
    const BLENDING_B: u16 = 1 << 12;
    const HEIGHTMAPS_B: u16 = 1 << 13;

    while let Some((id, key)) = cur.next_key()? {
        let bit = match key {
            b"DataVersion" => DATA_VERSION_B,
            b"xPos" => X_POS_B,
            b"zPos" => Z_POS_B,
            b"LastUpdate" => LAST_UPDATE_B,
            b"InhabitedTime" => INHABITED_B,
            b"status" | b"Status" => STATUS_B,
            b"isLightOn" => IS_LIGHT_ON_B,
            b"sections" => SECTIONS_B,
            b"block_entities" => BLOCK_ENTITIES_B,
            b"PostProcessing" => POST_PROCESSING_B,
            b"block_ticks" => BLOCK_TICKS_B,
            b"fluid_ticks" => FLUID_TICKS_B,
            b"blending_data" => BLENDING_B,
            b"Heightmaps" => HEIGHTMAPS_B,
            _ => 0,
        };
        if bit != 0 {
            if seen & bit != 0 {
                // `Compound`'s map keeps the last occurrence: the DOM
                // decides repeated modeled keys.
                return Err(Bail::Shape);
            }
            seen |= bit;
        }
        match (key, id) {
            (b"DataVersion", 3) => {
                if cur.i32()? < DATA_VERSION {
                    return Err(Bail::DataFix);
                }
            }
            (b"xPos", 3) => chunk.pos.x = cur.i32()?,
            (b"zPos", 3) => chunk.pos.z = cur.i32()?,
            (b"LastUpdate", 4) => chunk.last_update = cur.i64()?,
            (b"InhabitedTime", 4) => chunk.inhabited_time = cur.i64()?,
            (b"status" | b"Status", 8) => status = cur.string()?,
            (b"isLightOn", 1) => chunk.light_correct = cur.i8()? != 0,
            (b"sections", 9) => stream_sections(&mut cur, &mut chunk)?,
            (b"block_entities", 9) => {
                // Materialize the (small) list and reuse the DOM consumer:
                // elements arrive already `{"": v}`-unwrapped by `read_tag`.
                if let Tag::List(list) = cur.read_tag(id)? {
                    block_entities_from_list(&list, &mut chunk);
                }
            }
            (b"PostProcessing", 9) => stream_post_processing(&mut cur, &mut chunk)?,
            (b"block_ticks", 9) => {
                if let Tag::List(list) = cur.read_tag(id)? {
                    let ctx = format!("chunk {}:{} block_ticks", chunk.pos.x, chunk.pos.z);
                    chunk.block_ticks = saved_ticks_from_list(&list, &ctx);
                }
            }
            (b"fluid_ticks", 9) => {
                if let Tag::List(list) = cur.read_tag(id)? {
                    let ctx = format!("chunk {}:{} fluid_ticks", chunk.pos.x, chunk.pos.z);
                    chunk.fluid_ticks = saved_ticks_from_list(&list, &ctx);
                }
            }
            (b"blending_data", 10) => {
                if let Tag::Compound(b) = cur.read_tag(id)? {
                    chunk.blending = read_blending_packed(&b);
                }
            }
            (b"Heightmaps", _) => {
                let value = cur.read_tag(id)?;
                if let Tag::Compound(c) = &value {
                    heightmaps_present = true;
                    for (i, &kind) in HEIGHTMAP_KINDS.iter().enumerate() {
                        if let Some(data) = c.get_long_array(kind.nbt_key()) {
                            hm_seen[i] = true;
                            chunk.set_heightmap_raw(kind, data);
                        }
                    }
                } else {
                    heightmaps_present = false;
                    tracing::warn!(
                        "chunk {}:{}: 'Heightmaps' is not a compound; heightmaps recomputed and the stored value discarded on save",
                        chunk.pos.x, chunk.pos.z
                    );
                }
                if let Some(stripped) = strip_final_heightmaps(&value) {
                    chunk.extra.insert("Heightmaps", stripped);
                }
            }
            // Modeled keys with a non-canonical wire type: the DOM accessor
            // reads `None` and the field falls to its default — skip the
            // payload and keep the default. `yPos` is always skipped
            // (`chunk_from_nbt` never reads it).
            (b"DataVersion" | b"xPos" | b"yPos" | b"zPos" | b"LastUpdate" | b"InhabitedTime"
            | b"status" | b"Status" | b"isLightOn" | b"sections" | b"block_entities" | b"PostProcessing"
            | b"block_ticks" | b"fluid_ticks" | b"blending_data", _) => cur.skip(id)?,
            // Everything else is preserved verbatim in `extra` (except empty
            // `{starts:{}, References:{}}` structures skeleton, synthesized on save).
            (_, _) => {
                let owned = mc_nbt::Cursor::decode_key(key)?;
                let value = cur.read_tag(id)?;
                if !(owned == "structures" && is_empty_structures(&value)) {
                    chunk.extra.insert(owned, value);
                }
            }
        }
    }
    cur.compound_end();

    if status.is_empty() {
        return Ok(StreamOut::Missing);
    }
    chunk.status = status.into();
    if heightmaps_present {
        for (i, &kind) in HEIGHTMAP_KINDS.iter().enumerate() {
            if !hm_seen[i] {
                chunk_missing_heightmap(&mut chunk, kind);
            }
        }
    } else {
        chunk.prime_heightmaps();
    }

    // `ChunkAccess.initializeLightSources` (ChunkAccess): defer sky-source scanning
    // on already-lit (`isLightOn=true`) chunks until the first block/light edit (DM3).
    if !chunk.light_correct {
        chunk.ensure_sky_sources();
    }
    Ok(StreamOut::Chunk(chunk))
}



/// One `sections` element (a compound), decoded into `chunk`. Unknown keys
/// are materialized into the section's preserved extras (merged back on
/// save, exactly like the DOM reader), and a wrong wire type for
/// `Y`/`block_states`/`biomes`/`SkyLight`/`BlockLight` defaults exactly
/// like the `get_*` accessors returning `None` (with a warning).


fn stream_section_element(
    cur: &mut mc_nbt::Cursor<'_>,
    chunk: &mut Chunk,
    y: i8,
) -> Result<(), Bail> {
    let y32 = y as i32;
    let min_section = chunk.range.min_section();
    let content_idx = (y32 >= min_section
        && y32 <= min_section + chunk.range.section_count() as i32 - 1)
        .then_some((y32 - min_section) as usize);
    let light_idx = (y32 - chunk.range.min_light_section()) as usize;
    let mut sky = LightData::Absent;
    let mut block = LightData::Absent;
    let mut states: Option<PalettedContainer> = None;
    let mut biomes: Option<PalettedContainer> = None;
    let mut states_extra = Compound::new();
    let mut biomes_extra = Compound::new();
    // Unknown section keys, materialized verbatim (last occurrence wins,
    // like the DOM's `Compound` reader) and merged back on save.
    let mut extra = Compound::new();

    cur.compound_begin()?;
    while let Some((id, key)) = cur.next_key()? {
        match (key, id) {
            (b"Y", 1) => {
                let _ = cur.i8()?;
            }
            (b"block_states", 10) => {
                let (container, container_extra) =
                    stream_container(cur, ContainerKind::Blocks, chunk.pos, y32)?;
                states = Some(container);
                states_extra = container_extra;
            }
            (b"biomes", 10) => {
                let (container, container_extra) =
                    stream_container(cur, ContainerKind::Biomes, chunk.pos, y32)?;
                biomes = Some(container);
                biomes_extra = container_extra;
            }
            (b"SkyLight", 7) => sky = stream_nibble_layer(cur, "SkyLight")?,
            (b"BlockLight", 7) => block = stream_nibble_layer(cur, "BlockLight")?,
            // A wrong-typed modeled key is still its LAST occurrence:
            // `get_compound`/`get_byte_array` then read `None` and the
            // field falls back to its default.
            (b"block_states", _) => {
                cur.skip(id)?;
                states = None;
                states_extra = Compound::new();
                tracing::warn!(
                    "chunk {}:{} section {y32}: 'block_states' is not a compound; container discarded",
                    chunk.pos.x, chunk.pos.z
                );
            }
            (b"biomes", _) => {
                cur.skip(id)?;
                biomes = None;
                biomes_extra = Compound::new();
                tracing::warn!(
                    "chunk {}:{} section {y32}: 'biomes' is not a compound; container discarded",
                    chunk.pos.x, chunk.pos.z
                );
            }
            (b"SkyLight", _) => {
                cur.skip(id)?;
                sky = LightData::Absent;
                tracing::warn!(
                    "chunk {}:{} section {y32}: 'SkyLight' is not a byte array; light layer discarded",
                    chunk.pos.x, chunk.pos.z
                );
            }
            (b"BlockLight", _) => {
                cur.skip(id)?;
                block = LightData::Absent;
                tracing::warn!(
                    "chunk {}:{} section {y32}: 'BlockLight' is not a byte array; light layer discarded",
                    chunk.pos.x, chunk.pos.z
                );
            }
            (_, _) => {
                let owned = mc_nbt::Cursor::decode_key(key)?;
                let value = cur.read_tag(id)?;
                extra.insert(owned, value);
            }
        }
    }
    cur.compound_end();
    if !states_extra.is_empty() {
        extra.insert("block_states", Tag::Compound(states_extra));
    }
    if !biomes_extra.is_empty() {
        extra.insert("biomes", Tag::Compound(biomes_extra));
    }

    // Same order as the DOM: palettes first, then light rows, then content.
    let states = states.unwrap_or_else(|| PalettedContainer::new(ContainerKind::Blocks, BlockState::AIR.0));
    let biomes = biomes.unwrap_or_else(|| PalettedContainer::new(ContainerKind::Biomes, crate::biome_plains()));
    // Light-only rows record their stored layers as the save-time
    // fallback for a slot left without a layer (see the DOM reader).
    if content_idx.is_none() {
        chunk.set_orphan_light(y32, SectionLight { sky: sky.clone(), block: block.clone() });
    }
    if light_idx < chunk.light.len() {
        chunk.light[light_idx].sky = sky;
        chunk.light[light_idx].block = block;
        chunk.set_section_extra(y32, extra);
    } else {
        tracing::warn!(
            "chunk {}:{}: section {y32} outside light range",
            chunk.pos.x,
            chunk.pos.z
        );
        chunk.set_section_extra(y32, extra);
    }
    if let Some(i) = content_idx {
        chunk.set_section(i, Some(Section::new(states, biomes).into_shared_arc()));
    }
    Ok(())
}

/// `nibble_layer` streaming: a `SkyLight`/`BlockLight` byte array of exactly
/// `LAYER_BYTES` becomes a `Data`/`DataZero`/`Filled` layer straight from the input;
/// anything else warns-and-`Absent` exactly like the DOM.
fn stream_nibble_layer(cur: &mut mc_nbt::Cursor<'_>, key: &str) -> Result<LightData, Bail> {
    let bytes = cur.byte_array()?;
    Ok(if bytes.len() == LAYER_BYTES {
        LightData::from_nibble_slice(bytes)
    } else {
        tracing::warn!("{key} has {} bytes, expected {LAYER_BYTES}", bytes.len());
        LightData::Absent
    })
}

/// One `block_states`/`biomes` compound → `PalettedContainer`
/// (`unpack_container` + `PalettedContainer::unpack` semantics): `palette`
/// resolves through the same name→id tables, `data` feeds `unpack` for the
/// same error set (`EmptyPalette`, `MissingData`, `BadDataLen`). Non-list
/// `palette` reads as the empty list, non-array `data` as `None` — the DOM
/// accessors' `None` paths. A repeated `palette`/`data` key keeps the last,
/// like `Compound::insert`.
fn stream_container(
    cur: &mut mc_nbt::Cursor<'_>,
    kind: ContainerKind,
    pos: ChunkPos,
    sec_y: i32,
) -> Result<(PalettedContainer, Compound), Bail> {
    let mut palette: Vec<u16> = Vec::new();
    let mut data: Option<Vec<i64>> = None;
    // Unknown container keys, materialized verbatim (last occurrence wins,
    // like the DOM's `Compound`) so the caller can merge them back into
    // the container on save — exactly what `unpack_container` preserves.
    let mut extra = Compound::new();

    cur.compound_begin()?;
    while let Some((id, key)) = cur.next_key()? {
        match (key, id) {
            (b"palette", 9) => palette = stream_palette(cur, kind, pos, sec_y)?,
            (b"data", 12) => data = Some(cur.long_array()?),
            // `get_list`/`get_long_array` read a wrong-typed key as absent;
            // a duplicate keeps the last like `Compound::insert`.
            (b"palette", _) => {
                cur.skip(id)?;
                palette = Vec::new();
            }
            (b"data", _) => {
                cur.skip(id)?;
                data = None;
            }
            (_, _) => {
                let owned = mc_nbt::Cursor::decode_key(key)?;
                let value = cur.read_tag(id)?;
                extra.insert(owned, value);
            }
        }
    }
    cur.compound_end();
    let container = PalettedContainer::unpack(
        kind,
        &palette,
        data.as_deref(),
        |v| Some(*v),
        match kind {
            ContainerKind::Blocks => BlockState::AIR.0,
            ContainerKind::Biomes => crate::biome_plains(),
        },
        "chunk NBT",
    )?;
    Ok((container, extra))
}

/// The `palette` list of a `block_states`/`biomes` container, resolved to
/// registry ids with the same per-element handling as `tag_to_block_state` /
/// `biome_from_nbt` (same warnings, same air/plains defaults). Element ids
/// the streaming reader does not model (`{"": v}` compound wrappers handled
/// by `addAndUnwrap`) are materialized and resolved through the DOM helpers
/// so every entry shape lands identical.
fn stream_palette(
    cur: &mut mc_nbt::Cursor<'_>,
    kind: ContainerKind,
    pos: ChunkPos,
    sec_y: i32,
) -> Result<Vec<u16>, Bail> {
    let (element_id, count) = cur.list_begin()?;
    let mut entries = Vec::with_capacity(count.min(1024));
    for _ in 0..count {
        let value = match (kind, element_id) {
            (ContainerKind::Blocks, 8) => stream_block_state(cur, pos, sec_y)?,
            (ContainerKind::Biomes, 8) => stream_biome(cur, pos, sec_y)?,
            (_, 10) => {
                // Compound element: materialize + `addAndUnwrap`, then reuse
                // the DOM resolvers so `{"": v}` wrappers and every compound
                // shape behave identically.
                let tag = cur.read_tag(10)?;
                let tag = unwrap_list_element(tag);
                match kind {
                    ContainerKind::Blocks => {
                        tag_to_block_state(&tag, pos, sec_y).unwrap_or_else(|| {
                            tracing::warn!("chunk NBT: unknown palette entry, using default");
                            BlockState::AIR.0
                        })
                    }
                    ContainerKind::Biomes => {
                        biome_from_nbt(&tag, pos, sec_y).unwrap_or_else(|| {
                            tracing::warn!("chunk NBT: unknown palette entry, using default");
                            crate::biome_plains()
                        })
                    }
                }
            }
            (_, _) => {
                // Non-string/compound entry: the DOM resolver warns and
                // defaults identically for both kinds.
                cur.skip(element_id)?;
                match kind {
                    ContainerKind::Blocks => {
                        tracing::warn!(
                            "chunk {}:{} section {sec_y}: non-block-state palette entry",
                            pos.x, pos.z
                        );
                        BlockState::AIR.0
                    }
                    ContainerKind::Biomes => {
                        tracing::warn!(
                            "chunk {}:{} section {sec_y}: non-string biome entry",
                            pos.x, pos.z
                        );
                        crate::biome_plains()
                    }
                }
            }
        };
        entries.push(value);
    }
    cur.list_end();
    Ok(entries)
}

/// `ListTag.addAndUnwrap`/`tryUnwrap` on one materialized element: a compound
/// holding only the empty key unwraps to its value.
fn unwrap_list_element(tag: Tag) -> Tag {
    match tag {
        Tag::Compound(mut c) if c.len() == 1 && c.contains_key("") => {
            c.remove("").unwrap_or(Tag::Compound(c))
        }
        other => other,
    }
}

/// `tag_to_block_state`'s `Tag::String` arm without materializing the tag:
/// `state_from_name_and_props(name, &[])` with the same fallback to air.
fn stream_block_state(cur: &mut mc_nbt::Cursor<'_>, pos: ChunkPos, sec_y: i32) -> Result<u16, Bail> {
    let name = cur.string_ref()?;
    Ok(state_from_name_and_props(&name, &[])
        .unwrap_or_else(|| {
            tracing::warn!("chunk {}:{} section {sec_y}: unknown block '{name}'", pos.x, pos.z);
            BlockState::AIR
        })
        .0)
}

/// `biome_from_nbt`'s `Tag::String` arm without materializing the tag.
fn stream_biome(cur: &mut mc_nbt::Cursor<'_>, pos: ChunkPos, sec_y: i32) -> Result<u16, Bail> {
    let raw = cur.string_ref()?;
    Ok(if raw.contains(':') {
        match mc_data::synced::biome_id(&raw) {
            Some(id) => id,
            None => {
                tracing::warn!(
                    "chunk {}:{} section {sec_y}: unknown biome '{raw}' -> plains",
                    pos.x, pos.z
                );
                crate::biome_plains()
            }
        }
    } else {
        let namespaced = format!("minecraft:{raw}");
        match mc_data::synced::biome_id(&namespaced) {
            Some(id) => id,
            None => {
                tracing::warn!(
                    "chunk {}:{} section {sec_y}: unknown biome '{namespaced}' -> plains",
                    pos.x, pos.z
                );
                crate::biome_plains()
            }
        }
    })
}

/// `PostProcessing` (`addPackedPostProcess`, SerializableChunkData):
/// a list of per-section lists of `Short` packed offsets; non-list entries
/// and non-short elements drop exactly like the DOM's `filter_map`.
fn stream_post_processing(cur: &mut mc_nbt::Cursor<'_>, chunk: &mut Chunk) -> Result<(), Bail> {
    let (element_id, count) = cur.list_begin()?;
    let mut dropped_non_short = 0usize;
    let mut dropped_sections = 0usize;
    for section in 0..count {
        match element_id {
            9 => {
                // `Tag::List` element: the DOM `get_mut`s its slot (past the
                // section array the loop `break`s), then keeps only Shorts.
                let (inner_id, inner_count) = cur.list_begin()?;
                let has_slot = section < chunk.range.section_count();
                match inner_id {
                    2 => {
                        for _ in 0..inner_count {
                            let v = cur.i16()? as u16;
                            if has_slot {
                                chunk.push_post_processing(section, v);
                            }
                        }
                    }
                    10 => {
                        // A compound element could be the `{"": v}` wrapper
                        // unwrapping to a Short — DOM decides.
                        return Err(Bail::Shape);
                    }
                    _ => {
                        // Non-Short elements: `filter_map` drops them all.
                        dropped_non_short += inner_count as usize;
                        for _ in 0..inner_count {
                            cur.skip(inner_id)?;
                        }
                    }
                }
                cur.list_end();
                if !has_slot {
                    // `get_mut` missed → the DOM `break`s the outer loop.
                    dropped_sections = (count - section) as usize;
                    for _ in (section + 1)..count {
                        cur.skip(element_id)?;
                    }
                    break;
                }
            }
            10 => {
                // A `{"": v}` wrapper could unwrap to a list — DOM decides.
                return Err(Bail::Shape);
            }
            _ => {
                // Non-list element: the DOM `continue`s to the next entry.
                dropped_non_short += 1;
                cur.skip(element_id)?;
            }
        }
    }
    cur.list_end();
    if dropped_non_short > 0 || dropped_sections > 0 {
        tracing::warn!(
            "chunk {}:{}: PostProcessing discarded {dropped_non_short} non-short entries and {dropped_sections} sections beyond the section count",
            chunk.pos.x, chunk.pos.z
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chest_tag(x: i32, y: i32, z: i32) -> Compound {
        let mut tag = Compound::new();
        tag.insert("id", Tag::String("minecraft:chest".to_string()));
        tag.insert("x", Tag::Int(x));
        tag.insert("y", Tag::Int(y));
        tag.insert("z", Tag::Int(z));
        tag
    }

    /// Regression (staging beichen-meetups, bank48): the arena bank holds block
    /// entities without a type or without coordinates. Loading must skip them
    /// (vanilla `BlockEntity.loadStatic` skips an unknown type) instead of
    /// placing them at 0,0,0 with no type.
    #[test]
    fn load_skips_block_entities_without_type_or_position() {
        let mut chunk = Chunk::new(ChunkPos { x: 2, z: -3 }, HeightRange::OVERWORLD);
        chunk.block_entities.push((BlockPos { x: 35, y: 64, z: -45 }, chest_tag(35, 64, -45)));
        let mut nbt = chunk_to_nbt(&chunk);

        let mut untyped = Compound::new();
        untyped.insert("LootTable", Tag::String("minecraft:chests/simple_dungeon".to_string()));
        untyped.insert("x", Tag::Int(35));
        untyped.insert("y", Tag::Int(64));
        untyped.insert("z", Tag::Int(-45));
        let mut unknown = chest_tag(35, 64, -45);
        unknown.insert("id", Tag::String("minecraft:not_a_block_entity".to_string()));
        let mut no_position = chest_tag(0, 0, 0);
        no_position.remove("x");
        no_position.remove("y");
        no_position.remove("z");
        let list = List(vec![
            Tag::Compound(chest_tag(35, 64, -45)),
            Tag::Compound(untyped),
            Tag::Compound(unknown),
            Tag::Compound(no_position),
        ]);
        nbt.insert("block_entities", Tag::List(list));

        let loaded = chunk_from_nbt(&nbt, HeightRange::OVERWORLD)
            .unwrap()
            .expect("chunk with a status");
        assert_eq!(loaded.block_entities.len(), 1);
        assert_eq!(loaded.block_entities[0].0, BlockPos { x: 35, y: 64, z: -45 });
        assert_eq!(loaded.block_entities[0].1.get_str("id"), Some("minecraft:chest"));
    }

    /// The save path writes each entry's position (`saveMetadata`), so an
    /// in-memory tag without coordinates survives a save/load round trip.
    #[test]
    fn save_stamps_block_entity_position() {
        let mut chunk = Chunk::new(ChunkPos { x: 2, z: -3 }, HeightRange::OVERWORLD);
        let mut tag = Compound::new();
        tag.insert("id", Tag::String("minecraft:chest".to_string()));
        chunk.block_entities.push((BlockPos { x: 35, y: 70, z: -40 }, tag));

        let loaded = chunk_from_nbt(&chunk_to_nbt(&chunk), HeightRange::OVERWORLD)
            .unwrap()
            .expect("chunk with a status");
        assert_eq!(loaded.block_entities.len(), 1);
        assert_eq!(loaded.block_entities[0].0, BlockPos { x: 35, y: 70, z: -40 });
    }

    #[test]
    fn streaming_chunk_write_matches_dom_byte_for_byte() {
        let mut chunk = Chunk::new(ChunkPos { x: -7, z: 13 }, HeightRange::OVERWORLD);
        chunk.last_update = 123456;
        chunk.inhabited_time = 789;
        chunk.light_correct = true;
        let st = |n, p: &[(&str, &str)]| state_from_name_and_props(n, p).unwrap();
        chunk.set_block(BlockPos::new(-112, 64, 208), st("minecraft:stone", &[]));
        chunk.set_block(BlockPos::new(-111, 64, 208), st("minecraft:oak_log", &[("axis", "x")]));
        chunk.set_block(BlockPos::new(-110, 65, 208), st("minecraft:water", &[("level", "0")]));
        chunk.set_block(BlockPos::new(-109, -60, 209), st("minecraft:deepslate", &[("axis", "y")]));
        chunk.set_block(BlockPos::new(-108, 120, 210), st("minecraft:oak_leaves", &[("persistent", "true")]));
        let mut be1 = Compound::new();
        be1.put_str("id", "minecraft:chest");
        chunk.block_entities.push((BlockPos::new(-112, 65, 208), be1));
        let mut be2 = Compound::new();
        be2.put_int("x", 0);
        be2.put_str("id", "minecraft:furnace");
        be2.put_int("z", 0);
        chunk.block_entities.push((BlockPos::new(-111, 65, 208), be2));
        chunk.block_ticks.push(crate::chunk::SavedTick {
            name: "minecraft:oak_leaves".into(),
            pos: BlockPos::new(-108, 120, 210),
            delay: 5,
            priority: 0,
            extra: Some(std::sync::Arc::new({
                let mut data = Compound::new();
                data.put_long("dp_timer", 42);
                data
            })),
        });
        chunk.fluid_ticks.push(crate::chunk::SavedTick {
            name: "minecraft:water".into(),
            pos: BlockPos::new(-110, 65, 208),
            delay: 3,
            priority: -1,
            extra: None,
        });
        chunk.mark_post_processing(BlockPos::new(-110, 65, 208));
        chunk.blending = Some(BlendingPacked {
            min_section: -4,
            max_section: 20,
            heights: Some(vec![64.0; 16]),
            extra: Compound::new(),
        });
        chunk.extra.put_str("custom_extra", "keep_me");
        let mut old_hm = Compound::new();
        old_hm.put_long_array("WORLD_SURFACE_WG", vec![1, 2, 3]);
        old_hm.put_long_array("WORLD_SURFACE", vec![99]);
        chunk.extra.insert("Heightmaps", Tag::Compound(old_hm));
        let li = chunk.light_index(4).unwrap();
        chunk.light_for_mut(li).sky = LightData::Filled(15);
        chunk.light_for_mut(li).block = LightData::from_bytes(Box::new([0x5A; LAYER_BYTES]));

        let dom_tag = chunk_to_nbt(&chunk);
        let mut dom_bytes = Vec::new();
        mc_nbt::write_named("", &dom_tag, &mut dom_bytes).unwrap();

        let mut stream_bytes = Vec::new();
        write_chunk_nbt_bytes(&chunk, &mut stream_bytes).unwrap();

        assert_eq!(stream_bytes, dom_bytes, "streaming chunk NBT writer diverged from DOM");
        // Vanilla unwraps one layer before applying the block-state codec.
        // Our backwards-compatible reader also accepts a second layer, so
        // merely asserting a successful native reload misses this corruption.
        let (_, wire) = mc_nbt::read_named(&stream_bytes).unwrap();
        let section = wire.get_list("sections").unwrap().iter().filter_map(as_compound)
            .find(|s| s.get_byte("Y") == Some(4)).unwrap();
        let palette = section.get_compound("block_states").unwrap().get_list("palette").unwrap();
        assert!(palette.iter().any(|entry| as_str(entry) == Some("minecraft:stone")));
        assert!(palette.iter().filter_map(as_compound).all(|c| c.get_str("id").is_some()));

        let empty = Chunk::new(ChunkPos { x: 0, z: 0 }, HeightRange::OVERWORLD);
        let mut dom_empty = Vec::new();
        mc_nbt::write_named("", &chunk_to_nbt(&empty), &mut dom_empty).unwrap();
        let mut stream_empty = Vec::new();
        write_chunk_nbt_bytes(&empty, &mut stream_empty).unwrap();
        assert_eq!(stream_empty, dom_empty, "streaming empty chunk NBT diverged from DOM");
    }

    /// Unknown keys a newer vanilla build or a datapack stored in a chunk —
    /// at the root, in a section row, inside the `block_states`/`biomes`
    /// containers, in a border (light-only) row, and inside
    /// `blending_data` — must survive a load-mutate-save round trip through
    /// both the DOM and the streaming codecs, with their tag types intact.
    #[test]
    fn unknown_nbt_keys_round_trip_through_load_mutate_save() {
        let pos = ChunkPos::new(2, -3);
        let mut chunk = Chunk::new(pos, HeightRange::OVERWORLD);
        let stone = state_from_name_and_props("minecraft:stone", &[]).unwrap();
        chunk.set_block(BlockPos::new(35, 64, -45), stone);
        chunk.blending = Some(BlendingPacked {
            min_section: -4,
            max_section: 20,
            heights: None,
            extra: Compound::new(),
        });
        let mut tag = chunk_to_nbt(&chunk);

        // Root-level unknowns of every tag type.
        let mut nested = Compound::new();
        nested.put_str("inner", "value");
        let unknowns: Vec<(&str, Tag)> = vec![
            ("dp_byte", Tag::Byte(-3)),
            ("dp_short", Tag::Short(300)),
            ("dp_int", Tag::Int(-70_000)),
            ("dp_long", Tag::Long(9_000_000_000)),
            ("dp_float", Tag::Float(1.5)),
            ("dp_double", Tag::Double(-2.25)),
            ("dp_string", Tag::String("datapack".into())),
            ("dp_byte_array", Tag::ByteArray(vec![1, -2, 3])),
            ("dp_int_array", Tag::IntArray(vec![4, 5, 6])),
            ("dp_long_array", Tag::LongArray(vec![7, 8])),
            ("dp_list", Tag::List(List::from_vec(vec![
                Tag::String("a".into()),
                Tag::String("b".into()),
            ]))),
            ("dp_compound", Tag::Compound(nested)),
        ];
        for (k, v) in &unknowns {
            tag.insert(*k, v.clone());
        }
        // Section-row and container unknowns on the Y=4 row, plus a
        // border row (Y=-5) carrying only an unknown key.
        tag.get_mut("blending_data")
            .and_then(Tag::as_compound_mut)
            .expect("blending_data")
            .insert("dp_blend_note", Tag::Long(4242));
        let sections = tag.get_list_mut("sections").expect("sections");
        let mut found_row = false;
        for entry in sections.0.iter_mut() {
            let Tag::Compound(sec) = entry else { continue };
            if sec.get_byte("Y") == Some(4) {
                found_row = true;
                sec.put_str("dp_section_note", "keep-me");
                sec.insert("dp_section_ints", Tag::IntArray(vec![11, 12]));
                sec.get_compound_mut("block_states")
                    .expect("block_states")
                    .put_str("dp_container_note", "states-keep");
                sec.get_compound_mut("biomes")
                    .expect("biomes")
                    .insert("dp_biome_note", Tag::Int(99));
            }
        }
        assert!(found_row, "the stone section row exists");
        let mut border = Compound::new();
        border.put_byte("Y", -5);
        border.put_str("dp_border_note", "border-keep");
        sections.0.push(Tag::Compound(border));

        // Load, mutate (an unrelated block edit), and save again.
        let mut loaded = chunk_from_nbt(&tag, HeightRange::OVERWORLD)
            .unwrap()
            .expect("chunk with a status");
        let dirt = state_from_name_and_props("minecraft:dirt", &[]).unwrap();
        loaded.set_block(BlockPos::new(36, 64, -45), dirt);

        let assert_preserved = |saved: &Compound, via: &str| {
            for (k, want) in &unknowns {
                assert_eq!(saved.get(k), Some(want), "{via}: root key {k} preserved with its type");
            }
            let blending = saved.get_compound("blending_data").expect("blending_data");
            assert_eq!(blending.get_long("dp_blend_note"), Some(4242), "{via}: blending unknown");
            let sections = saved.get_list("sections").expect("sections");
            let row = |y: i8| {
                sections.0.iter().find_map(|e| match e {
                    Tag::Compound(s) if s.get_byte("Y") == Some(y) => Some(s),
                    _ => None,
                })
            };
            let sec4 = row(4).unwrap_or_else(|| panic!("{via}: section Y=4 row present"));
            assert_eq!(sec4.get_str("dp_section_note"), Some("keep-me"), "{via}: section unknown");
            assert_eq!(sec4.get_int_array("dp_section_ints"), Some(&[11, 12][..]), "{via}: section unknown");
            let bs = sec4.get_compound("block_states").expect("block_states");
            assert_eq!(bs.get_str("dp_container_note"), Some("states-keep"), "{via}: container unknown");
            let bi = sec4.get_compound("biomes").expect("biomes");
            assert_eq!(bi.get_int("dp_biome_note"), Some(99), "{via}: container unknown");
            let border = row(-5).unwrap_or_else(|| panic!("{via}: border row present"));
            assert_eq!(border.get_str("dp_border_note"), Some("border-keep"), "{via}: border unknown");
        };

        // DOM save.
        let dom_tag = chunk_to_nbt(&loaded);
        assert_preserved(&dom_tag, "DOM");

        // Streaming save: byte-identical to the DOM writer, same keys.
        let mut dom_bytes = Vec::new();
        mc_nbt::write_named("", &dom_tag, &mut dom_bytes).unwrap();
        let mut stream_bytes = Vec::new();
        write_chunk_nbt_bytes(&loaded, &mut stream_bytes).unwrap();
        assert_eq!(stream_bytes, dom_bytes, "streaming writer diverged from DOM with preserved unknowns");
        let (_n, stream_tag) = mc_nbt::read_named(&stream_bytes).unwrap();
        assert_preserved(&stream_tag, "streaming");

        // Reload through both readers: the in-memory preserved sets match.
        let via_dom = chunk_from_nbt(&dom_tag, HeightRange::OVERWORLD)
            .unwrap()
            .expect("chunk");
        let (via_stream, streamed) =
            chunk_from_nbt_bytes_path(&stream_bytes, HeightRange::OVERWORLD);
        assert!(streamed, "the canonical chunk takes the streaming reader");
        let via_stream = via_stream.unwrap().expect("chunk");
        for reloaded in [&via_dom, &via_stream] {
            let extra = reloaded.section_extra(4).expect("section extras recorded");
            assert_eq!(extra.get_str("dp_section_note"), Some("keep-me"));
            assert_eq!(
                extra.get_compound("block_states").and_then(|c| c.get_str("dp_container_note")),
                Some("states-keep")
            );
            assert_eq!(
                extra.get_compound("biomes").and_then(|c| c.get_int("dp_biome_note")),
                Some(99)
            );
            assert_eq!(
                reloaded.section_extra(-5).and_then(|e| e.get_str("dp_border_note")),
                Some("border-keep")
            );
            assert_eq!(
                reloaded.blending.as_ref().and_then(|b| b.extra.get_long("dp_blend_note")),
                Some(4242)
            );
            for (k, want) in &unknowns {
                assert_eq!(reloaded.extra.get(k), Some(want), "root key {k} in extra");
            }
        }
    }

    /// A stored light-only border row outside the content range (the
    /// End's Y=-1 row: below `min_y`, inside the light range) and a row
    /// outside the light range carry only light layers + unknown keys.
    /// They must survive load → (live slot cleared by light-engine
    /// bookkeeping) → save through both codecs, while a genuine live
    /// relight of the border slot wins over the stored record.
    #[test]
    fn end_light_only_border_section_round_trips_after_slot_cleared() {
        let range = HeightRange::for_dimension("minecraft:the_end");
        let pos = ChunkPos::new(-5, 3);
        let mut base = Chunk::new(pos, range);
        let stone = state_from_name_and_props("minecraft:stone", &[]).unwrap();
        base.set_block(BlockPos::new(-72, 64, 56), stone);
        let mut tag = chunk_to_nbt(&base);

        let sky_pattern: Vec<i8> = (0..LAYER_BYTES).map(|i| ((i * 7) % 256) as u8 as i8).collect();
        let block_pattern: Vec<i8> = (0..LAYER_BYTES).map(|i| ((i * 11 + 3) % 256) as u8 as i8).collect();
        let sections = tag.get_list_mut("sections").expect("sections");
        let mut border = Compound::new();
        border.put_byte_array("SkyLight", sky_pattern.clone());
        border.put_str("dp_border_note", "border-keep");
        border.put_byte("Y", -1);
        sections.0.push(Tag::Compound(border));
        let mut outside = Compound::new();
        outside.put_byte_array("BlockLight", block_pattern.clone());
        outside.put_int("dp_high", 17);
        outside.put_byte("Y", 17);
        sections.0.push(Tag::Compound(outside));

        let row = |saved: &Compound, y: i8| {
            saved
                .get_list("sections")
                .expect("sections")
                .0
                .iter()
                .find_map(|e| match e {
                    Tag::Compound(s) if s.get_byte("Y") == Some(y) => Some(s.clone()),
                    _ => None,
                })
        };
        let assert_rows = |saved: &Compound, via: &str| {
            let border = row(saved, -1).unwrap_or_else(|| panic!("{via}: Y=-1 row present"));
            assert_eq!(border.get_byte_array("SkyLight"), Some(&sky_pattern[..]), "{via}: border SkyLight");
            assert_eq!(border.get_str("dp_border_note"), Some("border-keep"), "{via}: border unknown");
            assert!(border.get("block_states").is_none(), "{via}: border row stays light-only");
            let outside = row(saved, 17).unwrap_or_else(|| panic!("{via}: Y=17 row present"));
            assert_eq!(outside.get_byte_array("BlockLight"), Some(&block_pattern[..]), "{via}: outside BlockLight");
            assert_eq!(outside.get_int("dp_high"), Some(17), "{via}: outside unknown");
        };

        // DOM load; the light engine leaves the border slot without a
        // layer, an unrelated block changes, and the save must still
        // carry the stored border row.
        let mut loaded = chunk_from_nbt(&tag, range).unwrap().expect("chunk with a status");
        assert!(loaded.orphan_light(-1).is_some(), "stored border light recorded at decode");
        loaded.light[0].sky = LightData::Absent;
        loaded.light[0].block = LightData::Absent;
        let dirt = state_from_name_and_props("minecraft:dirt", &[]).unwrap();
        loaded.set_block(BlockPos::new(-71, 64, 56), dirt);
        let dom = chunk_to_nbt(&loaded);
        assert_rows(&dom, "DOM");

        // Streaming save is byte-identical to the DOM save.
        let mut dom_bytes = Vec::new();
        mc_nbt::write_named("", &dom, &mut dom_bytes).unwrap();
        let mut stream_bytes = Vec::new();
        write_chunk_nbt_bytes(&loaded, &mut stream_bytes).unwrap();
        assert_eq!(stream_bytes, dom_bytes, "streaming writer diverged with orphan rows");

        // Streaming load records the same rows.
        let mut tag_bytes = Vec::new();
        mc_nbt::write_named("", &tag, &mut tag_bytes).unwrap();
        let (via_stream, used) = chunk_from_nbt_bytes_path(&tag_bytes, range);
        assert!(used, "canonical End chunk takes the streaming reader");
        let mut loaded = via_stream.unwrap().expect("chunk with a status");
        loaded.light[0].sky = LightData::Empty;
        assert_rows(&chunk_to_nbt(&loaded), "streaming load");

        // A genuine relight of the border slot wins over the record.
        let mut relit = chunk_from_nbt(&tag, range).unwrap().expect("chunk with a status");
        relit.light[0].sky = LightData::Filled(7);
        let saved = chunk_to_nbt(&relit);
        let border = row(&saved, -1).expect("Y=-1 row present after relight");
        assert_eq!(border.get_byte_array("SkyLight"), Some(&[0x77i8; LAYER_BYTES][..]), "live relight wins");

        // Idempotent: reload the saved form, clear again, save again.
        let mut again = chunk_from_nbt(&dom, range).unwrap().expect("chunk with a status");
        again.light[0].sky = LightData::Absent;
        assert_rows(&chunk_to_nbt(&again), "second round trip");
    }

    /// Malformed saved-tick entries (non-compound, missing codec fields)
    /// are discarded — with a warning, not a panic — while well-formed
    /// entries, including one carrying an unknown field, still load.
    #[test]
    fn malformed_saved_ticks_are_discarded_valid_ones_kept() {
        let mut chunk = Chunk::new(ChunkPos::new(0, 0), HeightRange::OVERWORLD);
        chunk.block_ticks.push(crate::chunk::SavedTick {
            name: "minecraft:oak_leaves".into(),
            pos: BlockPos::new(1, 64, 1),
            delay: 3,
            priority: 0,
            extra: None,
        });
        let mut tag = chunk_to_nbt(&chunk);
        let mut extra_field = Compound::new();
        extra_field.put_str("i", "minecraft:water");
        extra_field.put_int("x", 2);
        extra_field.put_int("y", 63);
        extra_field.put_int("z", 2);
        extra_field.put_int("t", 1);
        extra_field.put_int("p", 0);
        extra_field.put_str("dp_unknown", "keep-me");
        let mut missing = Compound::new();
        missing.put_str("i", "minecraft:fire");
        tag.insert(
            "block_ticks",
            Tag::List(List::from_vec(vec![
                Tag::String("not-a-tick".into()),
                Tag::Compound(missing),
                Tag::Compound(extra_field),
            ])),
        );

        let loaded = chunk_from_nbt(&tag, HeightRange::OVERWORLD)
            .unwrap()
            .expect("chunk with a status");
        assert_eq!(loaded.block_ticks.len(), 1);
        assert_eq!(loaded.block_ticks[0].name, "minecraft:water");
        let saved = chunk_to_nbt(&loaded);
        let tick = saved.get_list("block_ticks").unwrap().iter().find_map(as_compound).unwrap();
        assert_eq!(tick.get_str("dp_unknown"), Some("keep-me"));
        let mut bytes = Vec::new();
        write_chunk_nbt_bytes(&loaded, &mut bytes).unwrap();
        let streamed = chunk_from_nbt_bytes(&bytes, HeightRange::OVERWORLD).unwrap().unwrap();
        assert_eq!(streamed.block_ticks, loaded.block_ticks);
    }
}
