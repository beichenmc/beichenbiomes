//! Direct `mc-world` -> Bedrock Edition Version 9 `LevelChunk` (`0x3A`) encoder.
//!
//! Encodes Bedrock v9 subchunks directly from `&[Option<Arc<Section>>]` in a single pass
//! off the tick thread without serializing to Java bytes or zlib-compressing/decompressing.
//!
//! Wire layout of the `LevelChunk` payload:
//! 1. `sub_chunk_count` Version 9 subchunks (trailing all-air top sections trimmed):
//!    `[version = 9][num_storages = 1 or 2][sub_y: i8][layer0_paletted][optional layer1_waterlogging]`
//!    Layer 1 is emitted **only** when the subchunk contains at least one waterlogged block.
//! 2. `dimension_section_count` 3D paletted biome sections (expanded from Java's 4x4x4 biome
//!    containers; uniform sections emit a 2-3 byte single-valued palette `0x01`).
//! 3. Border blocks count (`0x00`).
//! 4. Zero or more consecutive Bedrock Network LE-VarInt NBT root compounds (root name `""`)
//!    for converted block entities.

use std::sync::Arc;

use bytes::Bytes;
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::{Compound, List, Tag};
use rustc_hash::FxHashMap;

use crate::packet::PacketParts;
use crate::section::{SECTION_SIZE, Section};

/// Bedrock `UpdateBlock` packet ID (`0x15`).
pub const PKT_BEDROCK_UPDATE_BLOCK: u32 = 0x15;
/// Bedrock `BlockActorData` / `BlockEntityData` packet ID (`0x38`).
pub const PKT_BEDROCK_BLOCK_ENTITY_DATA: u32 = 0x38;
/// Bedrock `LevelChunk` packet ID (`0x3A`).
pub const PKT_BEDROCK_LEVEL_CHUNK: u32 = 0x3A;
/// Bedrock `UpdateSubChunkBlocks` packet ID (`0xAC`).
pub const PKT_BEDROCK_UPDATE_SUB_CHUNK_BLOCKS: u32 = 0xAC;
/// Bedrock `SubChunk` packet ID (`0xAE`).
pub const PKT_BEDROCK_SUB_CHUNK: u32 = 0xAE;
/// Bedrock `SubChunkRequest` packet ID (`0xAF`).
pub const PKT_BEDROCK_SUB_CHUNK_REQUEST: u32 = 0xAF;

/// Bedrock `UpdateBlock` / `UpdateSubChunkBlocks` update flags.
pub const BLOCK_UPDATE_NEIGHBOURS: u32 = 1 << 0;
pub const BLOCK_UPDATE_NETWORK: u32 = 1 << 1;
pub const BLOCK_UPDATE_NO_GRAPHICS: u32 = 1 << 2;
pub const BLOCK_UPDATE_PRIORITY: u32 = 1 << 3;

/// Bedrock `SubChunkEntry` result codes (protocol 2225).
pub const SUB_CHUNK_RESULT_UNDEFINED: u8 = 0;
pub const SUB_CHUNK_RESULT_SUCCESS: u8 = 1;
pub const SUB_CHUNK_RESULT_CHUNK_NOT_FOUND: u8 = 2;
pub const SUB_CHUNK_RESULT_INVALID_DIMENSION: u8 = 3;
pub const SUB_CHUNK_RESULT_PLAYER_NOT_FOUND: u8 = 4;
pub const SUB_CHUNK_RESULT_INDEX_OUT_OF_BOUNDS: u8 = 5;
pub const SUB_CHUNK_RESULT_SUCCESS_ALL_AIR: u8 = 6;

/// Bedrock `SubChunkEntry` height-map type codes.
pub const HEIGHT_MAP_NONE: u8 = 0;
pub const HEIGHT_MAP_HAS_DATA: u8 = 1;
pub const HEIGHT_MAP_TOO_HIGH: u8 = 2;
pub const HEIGHT_MAP_TOO_LOW: u8 = 3;
pub const HEIGHT_MAP_ALL_COPIED: u8 = 4;

/// Trait decoupling `mc-world` from Bedrock mapping archives and transport crates.
///
/// Implementations (e.g. backed by `beichen-bedrock`'s runtime mapping table) provide
/// O(1) Java 26.3 -> Bedrock runtime ID lookups.
pub trait BedrockWorldMapper: Send + Sync {
    /// Map a Java 26.3 `BlockState` to `(bedrock_fnv1a_runtime_id, is_waterlogged)`.
    fn map_block_state(&self, java_state: BlockState) -> (u32, bool);

    /// Map a Java synced biome registry ID to a Bedrock biome ID.
    fn map_biome(&self, java_biome_id: u32) -> u32;

    /// Bedrock runtime ID for `minecraft:air`.
    fn air_runtime_id(&self) -> u32;

    /// Bedrock runtime ID for `minecraft:water` (level 0), emitted in storage layer 1
    /// for waterlogged blocks.
    fn water_runtime_id(&self) -> u32;
}

/// Optional block-state-level section obfuscator hook (e.g. inline Anti-Xray for Bedrock).
///
/// Receives `(all_sections, section_index, yzx_out)`.
/// - Returns `false` when the section contains no hidden ores (zero-copy fast path reads
///   directly from `Section`).
/// - Returns `true` after populating `yzx_out` with obfuscated Java `BlockState` IDs in
///   YZX order `(y << 8) | (z << 4) | x`.
pub type SectionBlockObfuscator =
    dyn Fn(&[Option<Arc<Section>>], usize, &mut [u16; SECTION_SIZE]) -> bool + Send + Sync;

/// Encoded Bedrock `LevelChunk` payload (subchunks + 3D biomes + border byte + block entities).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedBedrockChunkPayload {
    /// Number of Version 9 subchunks present at the start of `payload`.
    pub sub_chunk_count: u32,
    /// Raw `LevelChunk` data payload bytes (written after `cache_enabled` as a VarUInt32-prefixed slice).
    pub payload: Vec<u8>,
}

/// Encode a chunk's [`PacketParts`] directly into a Bedrock Version 9 [`EncodedBedrockChunkPayload`].
///
/// - Honors `obfuscator` (Anti-Xray) at the Java `BlockState` level prior to Bedrock mapping.
/// - Converts Java YZX `(y << 8) | (z << 4) | x` directly into Bedrock XZY `(x << 8) | (z << 4) | y`.
/// - Emits storage layer 1 (waterlogging) only for subchunks that actually contain waterlogged blocks.
/// - Trims trailing all-air top subchunks cleanly.
/// - Encodes full 3D paletted biomes for `dimension_section_count` sections.
/// - Appends `0x00` border-block count followed by Bedrock Network LE-VarInt NBT block entities.
pub fn encode_bedrock_chunk_payload(
    parts: PacketParts<'_>,
    mapper: &dyn BedrockWorldMapper,
    obfuscator: Option<&SectionBlockObfuscator>,
    min_section_y: i8,
    dimension_section_count: usize,
) -> EncodedBedrockChunkPayload {
    let air_rid = mapper.air_runtime_id();
    let water_rid = mapper.water_runtime_id();

    let total_sections = parts.sections.len().min(dimension_section_count);
    let mut top_non_air = total_sections;
    while top_non_air > 0 {
        let is_air = parts.sections[top_non_air - 1]
            .as_ref()
            .is_none_or(|s| s.has_only_air());
        if is_air {
            top_non_air -= 1;
        } else {
            break;
        }
    }

    let mut out = Vec::with_capacity(top_non_air * 512 + dimension_section_count * 4 + 256);

    // Reusable stack scratch for multi-block sections.
    let mut layer0 = [0u32; SECTION_SIZE];
    let mut layer1 = [0u32; SECTION_SIZE];
    let mut yzx_obf = [0u16; SECTION_SIZE];
    let mut palette_scratch: Vec<u32> = Vec::with_capacity(64);
    let mut indices_scratch = [0u16; SECTION_SIZE];
    let mut map_scratch: FxHashMap<u32, u16> = FxHashMap::default();

    // Track (subchunk_start_offset, all_air) so trailing all-air mapped sections are trimmed even
    // if a custom mapper maps a non-air Java state to Bedrock air.
    let mut emitted_offsets: Vec<(usize, bool)> = Vec::with_capacity(top_non_air);

    // 1. Version 9 subchunks
    for idx in 0..top_non_air {
        let start_off = out.len();
        let sub_y = min_section_y.wrapping_add(idx as i8);
        let Some(sec) = parts.sections[idx].as_deref() else {
            write_single_valued_v9_subchunk(&mut out, sub_y, air_rid, None);
            emitted_offsets.push((start_off, true));
            continue;
        };

        if sec.has_only_air() {
            write_single_valued_v9_subchunk(&mut out, sub_y, air_rid, None);
            emitted_offsets.push((start_off, true));
            continue;
        }

        // Fast path: uniform section with no obfuscation needed.
        let obfuscated = obfuscator.is_some_and(|obf| obf(parts.sections, idx, &mut yzx_obf));
        if !obfuscated
            && let Some(single_st) = sec.states.single_value()
        {
            let (rid, waterlogged) = mapper.map_block_state(BlockState(single_st));
            let layer1_rid = waterlogged.then_some(water_rid);
            write_single_valued_v9_subchunk(&mut out, sub_y, rid, layer1_rid);
            emitted_offsets.push((start_off, rid == air_rid && !waterlogged));
            continue;
        }

        // General path: convert Java YZX -> Bedrock XZY with run-length mapping cache.
        let mut has_waterlogged = false;
        let mut all_air = true;
        let mut last_java = u16::MAX;
        let mut last_mapped = (air_rid, false);

        for y in 0..16usize {
            let y_yzx = y << 8;
            for z in 0..16usize {
                let yz_yzx = y_yzx | (z << 4);
                let z_xzy = z << 4;
                for x in 0..16usize {
                    let java_idx = yz_yzx | x;
                    let raw_state = if obfuscated {
                        yzx_obf[java_idx]
                    } else {
                        sec.get_block_index(java_idx).0
                    };
                    let (rid, waterlogged) = if raw_state == last_java {
                        last_mapped
                    } else {
                        let m = mapper.map_block_state(BlockState(raw_state));
                        last_java = raw_state;
                        last_mapped = m;
                        m
                    };
                    let bedrock_idx = (x << 8) | z_xzy | y;
                    layer0[bedrock_idx] = rid;
                    if waterlogged {
                        if !has_waterlogged {
                            layer1.fill(air_rid);
                            has_waterlogged = true;
                        }
                        layer1[bedrock_idx] = water_rid;
                        all_air = false;
                    } else if rid != air_rid {
                        all_air = false;
                    }
                }
            }
        }

        out.push(9); // Version 9
        out.push(if has_waterlogged { 2 } else { 1 });
        out.push(sub_y as u8);
        encode_bedrock_paletted_storage(
            &mut out,
            &layer0,
            &mut palette_scratch,
            &mut indices_scratch,
            &mut map_scratch,
        );
        if has_waterlogged {
            encode_bedrock_paletted_storage(
                &mut out,
                &layer1,
                &mut palette_scratch,
                &mut indices_scratch,
                &mut map_scratch,
            );
        }
        emitted_offsets.push((start_off, all_air));
    }

    // Trim any trailing subchunks that mapped to all-air.
    while let Some(&(start_off, true)) = emitted_offsets.last() {
        out.truncate(start_off);
        emitted_offsets.pop();
    }
    let sub_chunk_count = emitted_offsets.len() as u32;

    // 2. 3D Paletted Biomes (one paletted 4096-entry biome storage per dimension section).
    let biome_sections = dimension_section_count.max(1);
    let default_biome = mapper.map_biome(crate::biome_plains() as u32);
    for idx in 0..biome_sections {
        let Some(Some(sec)) = parts.sections.get(idx) else {
            out.push(0x01);
            write_var_i32(&mut out, default_biome as i32);
            continue;
        };
        if let Some(single_java_biome) = sec.biomes.single_value() {
            let b_id = mapper.map_biome(single_java_biome as u32);
            out.push(0x01);
            write_var_i32(&mut out, b_id as i32);
            continue;
        }
        // Map all 4096 16×16×16 biome entries into Bedrock XZY storage and collapse
        // back to single-valued if all mapped Bedrock biomes are identical.
        let mut first = 0u32;
        let mut uniform = true;
        for x in 0..16usize {
            let x_off = x << 8;
            for z in 0..16usize {
                let xz_off = x_off | (z << 4);
                for y in 0..16usize {
                    let b_id = mapper.map_biome(sec.biomes.get(x, y, z) as u32);
                    let cell_idx = xz_off | y;
                    layer0[cell_idx] = b_id;
                    if cell_idx == 0 {
                        first = b_id;
                    } else if b_id != first {
                        uniform = false;
                    }
                }
            }
        }
        if uniform {
            out.push(0x01);
            write_var_i32(&mut out, first as i32);
        } else {
            encode_bedrock_paletted_storage(
                &mut out,
                &layer0,
                &mut palette_scratch,
                &mut indices_scratch,
                &mut map_scratch,
            );
        }
    }

    // 3. Border blocks count (Education Edition feature, always 0).
    out.push(0x00);

    // 4. Bedrock Network LE-VarInt NBT block entities.
    for (pos, tag) in parts.block_entities {
        let state = block_state_in_parts(parts, *pos);
        if let Some(bedrock_be) = convert_java_block_entity_to_bedrock_with_state(*pos, state, tag) {
            write_bedrock_network_nbt_compound(&mut out, "", &bedrock_be);
        }
    }

    EncodedBedrockChunkPayload {
        sub_chunk_count,
        payload: out,
    }
}

/// Encode a complete Bedrock `PKT_LEVEL_CHUNK` (`0x3A`) packet body (excluding packet ID header)
/// in BDS 1.26.66.1 (protocol `2225`) wire format into `Bytes`, ready to cache in `ChunkIo` /
/// `World` and send directly to Bedrock sessions.
pub fn encode_bedrock_level_chunk_body(
    cx: i32,
    cz: i32,
    dimension: i32,
    encoded: &EncodedBedrockChunkPayload,
) -> Bytes {
    let mut out = Vec::with_capacity(encoded.payload.len() + 28);
    write_var_i32(&mut out, cx);
    write_var_i32(&mut out, cz);
    write_var_i32(&mut out, dimension);
    write_var_u32(&mut out, encoded.sub_chunk_count);
    out.push(0); // SubChunkLimit: Optional<VarInt32> = None (full-chunk push)
    out.push(0); // CacheEnabled = false
    write_var_u32(&mut out, 0); // BlobHashes: empty slice
    write_var_u32(&mut out, encoded.payload.len() as u32);
    out.extend_from_slice(&encoded.payload);
    out.push(0); // ClientBiomeUpdate = false
    Bytes::from(out)
}

/// Encode a Bedrock `PKT_LEVEL_CHUNK` (`0x3A`) body in **subchunk-request mode** (BDS 1.26.66.1 /
/// protocol `2225` native streaming mode).
///
/// Emits `sub_chunk_count = 0` and `SubChunkLimit = Some(sub_chunk_limit)` (e.g. `24` for Overworld
/// or `-1` for unlimited), with `RawPayload` carrying only the 3D paletted biomes + border byte
/// (`0x00`) + chunk-level block entities. Clients then pull individual subchunks via
/// `SubChunkRequest` (`0xAF`) -> `SubChunk` (`0xAE`).
pub fn encode_bedrock_level_chunk_subchunk_mode(
    cx: i32,
    cz: i32,
    dimension: i32,
    parts: PacketParts<'_>,
    mapper: &dyn BedrockWorldMapper,
    dimension_section_count: usize,
    sub_chunk_limit: i32,
) -> Bytes {
    let mut payload = Vec::with_capacity(dimension_section_count * 4 + 128);
    let mut layer0 = [0u32; SECTION_SIZE];
    let mut palette_scratch: Vec<u32> = Vec::with_capacity(64);
    let mut indices_scratch = [0u16; SECTION_SIZE];
    let mut map_scratch: FxHashMap<u32, u16> = FxHashMap::default();

    let biome_sections = dimension_section_count.max(1);
    let default_biome = mapper.map_biome(crate::biome_plains() as u32);
    for idx in 0..biome_sections {
        let Some(Some(sec)) = parts.sections.get(idx) else {
            payload.push(0x01);
            write_var_i32(&mut payload, default_biome as i32);
            continue;
        };
        if let Some(single_java_biome) = sec.biomes.single_value() {
            let b_id = mapper.map_biome(single_java_biome as u32);
            payload.push(0x01);
            write_var_i32(&mut payload, b_id as i32);
            continue;
        }
        let mut first = 0u32;
        let mut uniform = true;
        for x in 0..16usize {
            let x_off = x << 8;
            for z in 0..16usize {
                let xz_off = x_off | (z << 4);
                for y in 0..16usize {
                    let b_id = mapper.map_biome(sec.biomes.get(x, y, z) as u32);
                    let cell_idx = xz_off | y;
                    layer0[cell_idx] = b_id;
                    if cell_idx == 0 {
                        first = b_id;
                    } else if b_id != first {
                        uniform = false;
                    }
                }
            }
        }
        if uniform {
            payload.push(0x01);
            write_var_i32(&mut payload, first as i32);
        } else {
            encode_bedrock_paletted_storage(
                &mut payload,
                &layer0,
                &mut palette_scratch,
                &mut indices_scratch,
                &mut map_scratch,
            );
        }
    }
    payload.push(0x00); // Border blocks count
    for (pos, tag) in parts.block_entities {
        let state = block_state_in_parts(parts, *pos);
        if let Some(bedrock_be) = convert_java_block_entity_to_bedrock_with_state(*pos, state, tag) {
            write_bedrock_network_nbt_compound(&mut payload, "", &bedrock_be);
        }
    }

    let mut out = Vec::with_capacity(payload.len() + 32);
    write_var_i32(&mut out, cx);
    write_var_i32(&mut out, cz);
    write_var_i32(&mut out, dimension);
    write_var_u32(&mut out, 0); // SubChunkCount = 0 in subchunk-request mode
    out.push(1); // SubChunkLimit: Some(limit)
    write_var_i32(&mut out, sub_chunk_limit);
    out.push(0); // CacheEnabled = false
    write_var_u32(&mut out, 0); // BlobHashes: empty
    write_var_u32(&mut out, payload.len() as u32);
    out.extend_from_slice(&payload);
    out.push(0); // ClientBiomeUpdate = false
    Bytes::from(out)
}

/// Decoded inbound Bedrock `SubChunkRequest` (`0xAF`, protocol `2225`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BedrockSubChunkRequest {
    pub dimension: i32,
    /// Absolute subchunk center `[cx, sub_y, cz]`.
    pub center: [i32; 3],
    /// Requested `[dx, dy, dz]` offsets relative to `center`.
    pub offsets: Vec<[i8; 3]>,
}

/// Decode a Bedrock `SubChunkRequest` (`0xAF`, protocol `2225`) packet body.
pub fn decode_bedrock_subchunk_request(body: &[u8]) -> Result<BedrockSubChunkRequest, &'static str> {
    let mut pos = 0usize;
    let dimension = read_var_i32_slice(body, &mut pos)?;
    let count = read_var_u32_slice(body, &mut pos)? as usize;
    if count > 4096 || pos.saturating_add(count.saturating_mul(3)) > body.len() {
        return Err("invalid SubChunkRequest offset count");
    }
    let mut offsets = Vec::with_capacity(count);
    for _ in 0..count {
        offsets.push([body[pos] as i8, body[pos + 1] as i8, body[pos + 2] as i8]);
        pos += 3;
    }
    if pos + 12 > body.len() {
        return Err("truncated SubChunkRequest center position");
    }
    let cx = i32::from_le_bytes(body[pos..pos + 4].try_into().unwrap());
    let cy = i32::from_le_bytes(body[pos + 4..pos + 8].try_into().unwrap());
    let cz = i32::from_le_bytes(body[pos + 8..pos + 12].try_into().unwrap());
    Ok(BedrockSubChunkRequest {
        dimension,
        center: [cx, cy, cz],
        offsets,
    })
}

/// One entry inside a Bedrock `SubChunk` (`0xAE`, protocol `2225`) response packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BedrockSubChunkEntry {
    pub offset: [i8; 3],
    pub result: u8,
    pub payload: Option<Vec<u8>>,
    pub height_map_type: u8,
    pub render_height_map_type: u8,
}

impl BedrockSubChunkEntry {
    /// Construct a non-payload error/empty entry (e.g. `SUB_CHUNK_RESULT_CHUNK_NOT_FOUND`,
    /// `SUB_CHUNK_RESULT_INDEX_OUT_OF_BOUNDS`, or `SUB_CHUNK_RESULT_SUCCESS_ALL_AIR`).
    pub fn empty(offset: [i8; 3], result: u8) -> Self {
        Self {
            offset,
            result,
            payload: None,
            height_map_type: HEIGHT_MAP_NONE,
            render_height_map_type: HEIGHT_MAP_NONE,
        }
    }
}

/// Encode a single Version 9 subchunk (plus any block entities residing inside that subchunk)
/// into a [`BedrockSubChunkEntry`] ready for [`encode_bedrock_subchunk_packet_body`].
pub fn encode_bedrock_subchunk_entry(
    parts: PacketParts<'_>,
    sub_y: i8,
    offset: [i8; 3],
    mapper: &dyn BedrockWorldMapper,
    obfuscator: Option<&SectionBlockObfuscator>,
) -> BedrockSubChunkEntry {
    let min_section_y = (parts.min_y >> 4) as i8;
    let rel_idx = i32::from(sub_y) - i32::from(min_section_y);
    if rel_idx < 0 || (rel_idx as usize) >= parts.sections.len() {
        return BedrockSubChunkEntry::empty(offset, SUB_CHUNK_RESULT_INDEX_OUT_OF_BOUNDS);
    }
    let idx = rel_idx as usize;
    let Some(sec) = parts.sections[idx].as_deref() else {
        return BedrockSubChunkEntry::empty(offset, SUB_CHUNK_RESULT_SUCCESS_ALL_AIR);
    };
    if sec.has_only_air() {
        return BedrockSubChunkEntry::empty(offset, SUB_CHUNK_RESULT_SUCCESS_ALL_AIR);
    }

    let air_rid = mapper.air_runtime_id();
    let water_rid = mapper.water_runtime_id();
    let mut out = Vec::with_capacity(512);
    let mut yzx_obf = [0u16; SECTION_SIZE];
    let obfuscated = obfuscator.is_some_and(|obf| obf(parts.sections, idx, &mut yzx_obf));

    if !obfuscated
        && let Some(single_st) = sec.states.single_value()
    {
        let (rid, waterlogged) = mapper.map_block_state(BlockState(single_st));
        if rid == air_rid && !waterlogged {
            return BedrockSubChunkEntry::empty(offset, SUB_CHUNK_RESULT_SUCCESS_ALL_AIR);
        }
        write_single_valued_v9_subchunk(&mut out, sub_y, rid, waterlogged.then_some(water_rid));
    } else {
        let mut layer0 = [0u32; SECTION_SIZE];
        let mut layer1 = [0u32; SECTION_SIZE];
        let mut has_waterlogged = false;
        let mut all_air = true;
        let mut last_java = u16::MAX;
        let mut last_mapped = (air_rid, false);

        for y in 0..16usize {
            let y_yzx = y << 8;
            for z in 0..16usize {
                let yz_yzx = y_yzx | (z << 4);
                let z_xzy = z << 4;
                for x in 0..16usize {
                    let java_idx = yz_yzx | x;
                    let raw_state = if obfuscated {
                        yzx_obf[java_idx]
                    } else {
                        sec.get_block_index(java_idx).0
                    };
                    let (rid, waterlogged) = if raw_state == last_java {
                        last_mapped
                    } else {
                        let m = mapper.map_block_state(BlockState(raw_state));
                        last_java = raw_state;
                        last_mapped = m;
                        m
                    };
                    let bedrock_idx = (x << 8) | z_xzy | y;
                    layer0[bedrock_idx] = rid;
                    if waterlogged {
                        if !has_waterlogged {
                            layer1.fill(air_rid);
                            has_waterlogged = true;
                        }
                        layer1[bedrock_idx] = water_rid;
                        all_air = false;
                    } else if rid != air_rid {
                        all_air = false;
                    }
                }
            }
        }
        if all_air {
            return BedrockSubChunkEntry::empty(offset, SUB_CHUNK_RESULT_SUCCESS_ALL_AIR);
        }
        let mut palette_scratch = Vec::with_capacity(64);
        let mut indices_scratch = [0u16; SECTION_SIZE];
        let mut map_scratch = FxHashMap::default();
        out.push(9);
        out.push(if has_waterlogged { 2 } else { 1 });
        out.push(sub_y as u8);
        encode_bedrock_paletted_storage(
            &mut out,
            &layer0,
            &mut palette_scratch,
            &mut indices_scratch,
            &mut map_scratch,
        );
        if has_waterlogged {
            encode_bedrock_paletted_storage(
                &mut out,
                &layer1,
                &mut palette_scratch,
                &mut indices_scratch,
                &mut map_scratch,
            );
        }
    }

    // Append Bedrock LE-VarInt NBT block entities belonging to this subchunk Y.
    for (pos, tag) in parts.block_entities {
        if (pos.y >> 4) == i32::from(sub_y) {
            let state = block_state_in_parts(parts, *pos);
            if let Some(bedrock_be) = convert_java_block_entity_to_bedrock_with_state(*pos, state, tag) {
                write_bedrock_network_nbt_compound(&mut out, "", &bedrock_be);
            }
        }
    }

    BedrockSubChunkEntry {
        offset,
        result: SUB_CHUNK_RESULT_SUCCESS,
        payload: Some(out),
        height_map_type: HEIGHT_MAP_NONE,
        render_height_map_type: HEIGHT_MAP_NONE,
    }
}

/// Encode a complete Bedrock `SubChunk` (`0xAE`, protocol `2225`) packet body into `Bytes`.
pub fn encode_bedrock_subchunk_packet_body(
    dimension: i32,
    center: [i32; 3],
    entries: &[BedrockSubChunkEntry],
) -> Bytes {
    let est: usize = entries
        .iter()
        .map(|e| e.payload.as_ref().map_or(12, |p| p.len() + 16))
        .sum();
    let mut out = Vec::with_capacity(est + 24);
    out.push(0); // CacheEnabled = false
    write_var_i32(&mut out, dimension);
    // SubChunkPos: 3 x i32_le (protocol 2225)
    out.extend_from_slice(&center[0].to_le_bytes());
    out.extend_from_slice(&center[1].to_le_bytes());
    out.extend_from_slice(&center[2].to_le_bytes());
    write_var_u32(&mut out, entries.len() as u32);
    for entry in entries {
        out.push(entry.offset[0] as u8);
        out.push(entry.offset[1] as u8);
        out.push(entry.offset[2] as u8);
        out.push(entry.result);
        match &entry.payload {
            Some(bytes) => {
                out.push(1); // Optional<ByteSlice> = Some
                write_var_u32(&mut out, bytes.len() as u32);
                out.extend_from_slice(bytes);
            }
            None => out.push(0), // Optional<ByteSlice> = None
        }
        out.push(entry.height_map_type);
        out.push(0); // HeightMapData = None
        out.push(entry.render_height_map_type);
        out.push(0); // RenderHeightMapData = None
        out.push(0); // BlobHash = None
    }
    Bytes::from(out)
}

/// Encode a Bedrock `UpdateBlock` (`0x15`, protocol `2225`) packet body.
pub fn encode_bedrock_update_block(
    pos: BlockPos,
    block_runtime_id: u32,
    flags: u32,
    layer: u32,
) -> Bytes {
    let mut out = Vec::with_capacity(24);
    write_bedrock_block_pos(&mut out, pos);
    write_var_u32(&mut out, block_runtime_id);
    write_var_u32(&mut out, flags);
    write_var_u32(&mut out, layer);
    Bytes::from(out)
}

/// Encode a Layer 0 + Layer 1 (waterlogging) pair of Bedrock `UpdateBlock` (`0x15`) packet bodies
/// for a single live Java block-state change.
pub fn encode_bedrock_update_block_pair(
    pos: BlockPos,
    java_state: BlockState,
    mapper: &dyn BedrockWorldMapper,
    flags: u32,
) -> (Bytes, Bytes) {
    let (rid, waterlogged) = mapper.map_block_state(java_state);
    let layer0 = encode_bedrock_update_block(pos, rid, flags, 0);
    let layer1_rid = if waterlogged {
        mapper.water_runtime_id()
    } else {
        mapper.air_runtime_id()
    };
    let layer1 = encode_bedrock_update_block(pos, layer1_rid, flags, 1);
    (layer0, layer1)
}

/// One Java block change to batch into Bedrock `UpdateSubChunkBlocks` (`0xAC`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BedrockBlockChange {
    pub pos: BlockPos,
    pub java_state: BlockState,
}

/// Encode a Bedrock `UpdateSubChunkBlocks` (`0xAC`, protocol `2225`) packet body for a batch
/// of block changes inside a subchunk (with automatic Layer 0 + Layer 1 waterlogging split).
pub fn encode_bedrock_update_subchunk_blocks(
    subchunk_origin: BlockPos,
    changes: &[BedrockBlockChange],
    mapper: &dyn BedrockWorldMapper,
    flags: u32,
) -> Bytes {
    let air_rid = mapper.air_runtime_id();
    let water_rid = mapper.water_runtime_id();

    let mut layer0_entries: Vec<(BlockPos, u32)> = Vec::with_capacity(changes.len());
    let mut layer1_entries: Vec<(BlockPos, u32)> = Vec::new();
    for ch in changes {
        let (rid, waterlogged) = mapper.map_block_state(ch.java_state);
        layer0_entries.push((ch.pos, rid));
        if waterlogged {
            layer1_entries.push((ch.pos, water_rid));
        } else {
            // Clear any prior waterlogging on layer 1 when a block is updated.
            layer1_entries.push((ch.pos, air_rid));
        }
    }

    let mut out = Vec::with_capacity(24 + (layer0_entries.len() + layer1_entries.len()) * 20);
    write_bedrock_block_pos(&mut out, subchunk_origin);

    write_var_u32(&mut out, layer0_entries.len() as u32);
    for (pos, rid) in layer0_entries {
        write_bedrock_block_pos(&mut out, pos);
        write_var_u32(&mut out, rid);
        write_var_u32(&mut out, flags);
        write_var_u64(&mut out, 0); // SyncedUpdateEntityUniqueID = 0
        write_var_u32(&mut out, 0); // SyncedUpdateType = 0
    }

    write_var_u32(&mut out, layer1_entries.len() as u32);
    for (pos, rid) in layer1_entries {
        write_bedrock_block_pos(&mut out, pos);
        write_var_u32(&mut out, rid);
        write_var_u32(&mut out, flags);
        write_var_u64(&mut out, 0); // SyncedUpdateEntityUniqueID = 0
        write_var_u32(&mut out, 0); // SyncedUpdateType = 0
    }

    Bytes::from(out)
}

/// Encode a Bedrock `BlockActorData` / `BlockEntityData` (`0x38`, protocol `2225`) packet body
/// for a live block-entity update, or `None` if `java_be` has no recognized Java block-entity `id`.
pub fn encode_bedrock_block_entity_data(pos: BlockPos, java_be: &Compound) -> Option<Bytes> {
    encode_bedrock_block_entity_data_with_state(pos, None, java_be)
}

/// Like [`encode_bedrock_block_entity_data`], additionally inspecting `state` (when available)
/// to synthesize double-chest `pairx`/`pairz`/`pairlead`, banner/bed base colors, and shulker facing.
pub fn encode_bedrock_block_entity_data_with_state(
    pos: BlockPos,
    state: Option<BlockState>,
    java_be: &Compound,
) -> Option<Bytes> {
    let bedrock_be = convert_java_block_entity_to_bedrock_with_state(pos, state, java_be)?;
    let mut out = Vec::with_capacity(64);
    write_bedrock_block_pos(&mut out, pos);
    write_bedrock_network_nbt_compound(&mut out, "", &bedrock_be);
    Some(Bytes::from(out))
}

/// Convenience helper: encode [`PacketParts`] directly into a ready-to-send Bedrock
/// `PKT_LEVEL_CHUNK` (`0x3A`) body `Bytes`.
pub fn frame_bedrock_chunk_packet(
    pos: ChunkPos,
    dimension: i32,
    parts: PacketParts<'_>,
    mapper: &dyn BedrockWorldMapper,
    obfuscator: Option<&SectionBlockObfuscator>,
) -> Bytes {
    let min_section_y = (parts.min_y >> 4) as i8;
    let dimension_section_count = parts.sections.len().max(1);
    let encoded = encode_bedrock_chunk_payload(
        parts,
        mapper,
        obfuscator,
        min_section_y,
        dimension_section_count,
    );
    encode_bedrock_level_chunk_body(pos.x, pos.z, dimension, &encoded)
}

#[inline]
fn write_single_valued_v9_subchunk(
    out: &mut Vec<u8>,
    sub_y: i8,
    layer0_rid: u32,
    layer1_rid: Option<u32>,
) {
    out.push(9); // Version 9
    out.push(if layer1_rid.is_some() { 2 } else { 1 });
    out.push(sub_y as u8);
    out.push(0x01); // 0 bpb, network flag = 1
    write_var_i32(out, layer0_rid as i32);
    if let Some(l1) = layer1_rid {
        out.push(0x01);
        write_var_i32(out, l1 as i32);
    }
}

/// Encode 4096 Bedrock runtime/biome IDs (already in XZY order) into Bedrock network paletted
/// storage using the smallest legal bits-per-block (`0` single-valued `0x01`, or `1,2,3,4,5,6,8,16`).
fn encode_bedrock_paletted_storage(
    out: &mut Vec<u8>,
    values: &[u32; SECTION_SIZE],
    palette: &mut Vec<u32>,
    indices: &mut [u16; SECTION_SIZE],
    index_map: &mut FxHashMap<u32, u16>,
) {
    palette.clear();
    index_map.clear();

    let mut using_map = false;
    let mut last_val = values[0];
    palette.push(last_val);
    let mut last_idx = 0u16;
    indices[0] = 0;

    for i in 1..SECTION_SIZE {
        let v = values[i];
        if v == last_val {
            indices[i] = last_idx;
            continue;
        }
        let idx = if !using_map {
            if let Some(pos) = palette.iter().position(|&p| p == v) {
                pos as u16
            } else {
                let next = palette.len() as u16;
                palette.push(v);
                if palette.len() > 16 {
                    for (pi, &pv) in palette.iter().enumerate() {
                        index_map.insert(pv, pi as u16);
                    }
                    using_map = true;
                }
                next
            }
        } else {
            *index_map.entry(v).or_insert_with(|| {
                let next = palette.len() as u16;
                palette.push(v);
                next
            })
        };
        last_val = v;
        last_idx = idx;
        indices[i] = idx;
    }

    if palette.len() <= 1 {
        out.push(0x01);
        write_var_i32(out, palette.first().copied().unwrap_or(0) as i32);
        return;
    }

    let bpb: u8 = match palette.len() {
        2 => 1,
        3..=4 => 2,
        5..=8 => 3,
        9..=16 => 4,
        17..=32 => 5,
        33..=64 => 6,
        65..=256 => 8,
        _ => 16,
    };

    // Header byte: `(bpb << 1) | 1` (LSB 1 = network runtime IDs).
    out.push((bpb << 1) | 1);

    let bpb_usize = usize::from(bpb);
    let entries_per_word = 32usize / bpb_usize;
    let word_count = SECTION_SIZE.div_ceil(entries_per_word);
    out.reserve(word_count * 4 + palette.len() * 5 + 8);

    for word_idx in 0..word_count {
        let mut word = 0u32;
        let base = word_idx * entries_per_word;
        let end = (base + entries_per_word).min(SECTION_SIZE);
        for (slot, &pal_idx) in indices[base..end].iter().enumerate() {
            word |= u32::from(pal_idx) << (slot * bpb_usize);
        }
        out.extend_from_slice(&word.to_le_bytes());
    }

    write_var_i32(out, palette.len() as i32);
    for &rid in palette.iter() {
        write_var_i32(out, rid as i32);
    }
}

// ============================================================================
// Bedrock Block Entity Conversion (Java 26.3 Compound -> Bedrock LE-VarInt NBT)
// ============================================================================

/// Look up the block state at world position `pos` inside a chunk's [`PacketParts`].
fn block_state_in_parts(parts: PacketParts<'_>, pos: BlockPos) -> Option<BlockState> {
    let rel_y = pos.y.checked_sub(parts.min_y)?;
    if rel_y < 0 {
        return None;
    }
    let sec_idx = (rel_y >> 4) as usize;
    let sec = parts.sections.get(sec_idx)?.as_deref()?;
    let lx = (pos.x & 15) as usize;
    let ly = (rel_y & 15) as usize;
    let lz = (pos.z & 15) as usize;
    Some(sec.get_block(lx, ly, lz))
}

/// Compute Bedrock double-chest pairing metadata `(pairx, pairz, pairlead)` from a Java
/// chest/trapped-chest block state (`facing` + `type=left|right`).
///
/// Returns `None` for non-chests or `type=single` chests.
/// - Java `type == "left"` connects clockwise from `facing` (`pairlead = false`).
/// - Java `type == "right"` connects counter-clockwise from `facing` (`pairlead = true`,
///   matching Java `DoubleBlockCombiner` first/top half and Bedrock's lead half).
pub fn chest_double_pair(pos: BlockPos, state: BlockState) -> Option<(i32, i32, bool)> {
    let name = state.block().name();
    if name == "minecraft:ender_chest" || !name.ends_with("chest") {
        return None;
    }
    let chest_type = state.property("type")?;
    if chest_type != "left" && chest_type != "right" {
        return None;
    }
    let facing = state.property("facing")?;
    let is_left = chest_type == "left";
    // Clockwise from facing for `left`; counter-clockwise for `right`.
    let (dx, dz) = match (facing, is_left) {
        ("north", true) | ("south", false) => (1, 0),   // east
        ("north", false) | ("south", true) => (-1, 0),  // west
        ("east", true) | ("west", false) => (0, 1),     // south
        ("east", false) | ("west", true) => (0, -1),    // north
        _ => return None,
    };
    Some((pos.x + dx, pos.z + dz, !is_left))
}

fn color_prefix_from_block_name(name: &str, suffixes: &[&str]) -> Option<i32> {
    let short = name.strip_prefix("minecraft:").unwrap_or(name);
    for suf in suffixes {
        if let Some(color) = short.strip_suffix(suf) {
            return match color {
                "white" => Some(0),
                "orange" => Some(1),
                "magenta" => Some(2),
                "light_blue" => Some(3),
                "yellow" => Some(4),
                "lime" => Some(5),
                "pink" => Some(6),
                "gray" => Some(7),
                "light_gray" => Some(8),
                "cyan" => Some(9),
                "purple" => Some(10),
                "blue" => Some(11),
                "brown" => Some(12),
                "green" => Some(13),
                "red" => Some(14),
                "black" => Some(15),
                _ => None,
            };
        }
    }
    None
}

fn facing_name_to_bedrock_byte(facing: &str) -> Option<i8> {
    Some(match facing {
        "down" => 0,
        "up" => 1,
        "north" => 2,
        "south" => 3,
        "west" => 4,
        "east" => 5,
        _ => return None,
    })
}

/// Convert a Java 26.3 stored block entity compound into a Bedrock Edition block entity compound.
///
/// Returns `None` if the block entity has no recognized Java `id`.
pub fn convert_java_block_entity_to_bedrock(pos: BlockPos, java: &Compound) -> Option<Compound> {
    convert_java_block_entity_to_bedrock_with_state(pos, None, java)
}

/// Convert a Java 26.3 block entity compound + optional Java [`BlockState`] into a Bedrock
/// Edition block entity compound.
///
/// When `state` is supplied:
/// - Double chests (`type=left|right`) receive Bedrock `pairx`, `pairz`, and `pairlead` tags.
/// - Banners/beds derive base color from the block name when absent from NBT.
/// - Shulker boxes derive `facing` from the block state when absent from NBT.
pub fn convert_java_block_entity_to_bedrock_with_state(
    pos: BlockPos,
    state: Option<BlockState>,
    java: &Compound,
) -> Option<Compound> {
    let java_id = java.get_str("id")?;
    let bedrock_id = java_block_entity_id_to_bedrock(java_id)?;

    let mut out = Compound::new();
    out.put_str("id", bedrock_id);
    out.put_int("x", pos.x);
    out.put_int("y", pos.y);
    out.put_int("z", pos.z);
    out.insert("isMovable", Tag::Byte(1));

    match java_id {
        "minecraft:sign" | "minecraft:hanging_sign" => {
            let front = convert_sign_side(java.get_compound("front_text"));
            let back = convert_sign_side(java.get_compound("back_text"));
            out.insert("FrontText", Tag::Compound(front));
            out.insert("BackText", Tag::Compound(back));
            let waxed = java.get_byte("is_waxed").unwrap_or(0);
            out.insert("IsWaxed", Tag::Byte(if waxed != 0 { 1 } else { 0 }));
            out.insert("LockedForEditingBy", Tag::Long(-1));
        }
        "minecraft:chest" | "minecraft:trapped_chest" | "minecraft:copper_chest" => {
            out.insert("Findable", Tag::Byte(0));
            if let Some((pairx, pairz, pairlead)) = state.and_then(|s| chest_double_pair(pos, s)) {
                out.put_int("pairx", pairx);
                out.put_int("pairz", pairz);
                out.insert("pairlead", Tag::Byte(if pairlead { 1 } else { 0 }));
            }
            copy_custom_name(java, &mut out);
        }
        "minecraft:barrel" | "minecraft:ender_chest" | "minecraft:enchanting_table" => {
            copy_custom_name(java, &mut out);
        }
        "minecraft:shulker_box" => {
            let facing = java
                .get_byte("facing")
                .or_else(|| {
                    state
                        .and_then(|s| s.property("facing"))
                        .and_then(facing_name_to_bedrock_byte)
                })
                .unwrap_or(1);
            out.insert("facing", Tag::Byte(facing));
            copy_custom_name(java, &mut out);
        }
        "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker" => {
            let burn_time = java
                .get_short("lit_time_remaining")
                .or_else(|| java.get_int("lit_time_remaining").map(|v| v as i16))
                .or_else(|| java.get_short("BurnTime"))
                .unwrap_or(0);
            let cook_time = java
                .get_short("cooking_time_spent")
                .or_else(|| java.get_int("cooking_time_spent").map(|v| v as i16))
                .or_else(|| java.get_short("CookTime"))
                .unwrap_or(0);
            let burn_duration = java
                .get_short("lit_total_time")
                .or_else(|| java.get_int("lit_total_time").map(|v| v as i16))
                .unwrap_or(0);
            out.insert("BurnTime", Tag::Short(burn_time));
            out.insert("CookTime", Tag::Short(cook_time));
            out.insert("BurnDuration", Tag::Short(burn_duration));
            copy_custom_name(java, &mut out);
        }
        "minecraft:banner" => {
            // Base color: Bedrock banner color is `15 - java_dye_id` (default 15 = white).
            let java_base = java.get_int("Base").or_else(|| {
                state.and_then(|s| {
                    color_prefix_from_block_name(s.block().name(), &["_wall_banner", "_banner"])
                })
            });
            let base = java_base.map(|c| (15 - c).clamp(0, 15)).unwrap_or(15);
            out.put_int("Base", base);
            out.put_int("Type", 0);
            if let Some(Tag::List(patterns)) = java.get("patterns") {
                let mut bedrock_patterns = Vec::with_capacity(patterns.0.len());
                for item in &patterns.0 {
                    if let Tag::Compound(pat) = item {
                        let pat_name = pat.get_str("pattern").unwrap_or("");
                        let code = java_banner_pattern_to_bedrock_code(pat_name);
                        let color_name = pat.get_str("color").unwrap_or("white");
                        let color_id = 15 - dye_color_name_to_java_id(color_name);
                        let mut p = Compound::new();
                        p.put_str("Pattern", code);
                        p.put_int("Color", color_id);
                        bedrock_patterns.push(Tag::Compound(p));
                    }
                }
                if !bedrock_patterns.is_empty() {
                    out.insert("Patterns", Tag::List(List(bedrock_patterns)));
                }
            }
            copy_custom_name(java, &mut out);
        }
        "minecraft:skull" => {
            let skull_type = java.get_byte("SkullType").unwrap_or(3);
            let rotation = java.get_float("Rotation").unwrap_or(0.0);
            out.insert("SkullType", Tag::Byte(skull_type));
            out.insert("Rotation", Tag::Float(rotation));
            out.insert("DoingAnimation", Tag::Byte(0));
            out.put_int("MouthTickCount", 0);
        }
        "minecraft:mob_spawner" => {
            let entity_id = java
                .get_compound("SpawnData")
                .and_then(|sd| sd.get_compound("entity"))
                .and_then(|ent| ent.get_str("id"))
                .unwrap_or("minecraft:pig");
            out.put_str("EntityIdentifier", entity_id);
            out.insert("Delay", Tag::Short(java.get_short("Delay").unwrap_or(20)));
            out.insert(
                "MinSpawnDelay",
                Tag::Short(java.get_short("MinSpawnDelay").unwrap_or(200)),
            );
            out.insert(
                "MaxSpawnDelay",
                Tag::Short(java.get_short("MaxSpawnDelay").unwrap_or(800)),
            );
            out.insert(
                "SpawnCount",
                Tag::Short(java.get_short("SpawnCount").unwrap_or(4)),
            );
            out.insert(
                "MaxNearbyEntities",
                Tag::Short(java.get_short("MaxNearbyEntities").unwrap_or(6)),
            );
            out.insert(
                "RequiredPlayerRange",
                Tag::Short(java.get_short("RequiredPlayerRange").unwrap_or(16)),
            );
            out.insert(
                "SpawnRange",
                Tag::Short(java.get_short("SpawnRange").unwrap_or(4)),
            );
            out.insert("DisplayEntityWidth", Tag::Float(0.8));
            out.insert("DisplayEntityHeight", Tag::Float(1.8));
            out.insert("DisplayEntityScale", Tag::Float(1.0));
        }
        "minecraft:campfire" => {
            if let Some(Tag::IntArray(times)) = java.get("CookingTimes") {
                for (i, &t) in times.iter().take(4).enumerate() {
                    out.put_int(&format!("ItemTime{}", i + 1), t);
                }
            }
        }
        "minecraft:beacon" => {
            let primary = java
                .get_str("primary_effect")
                .map(effect_name_to_bedrock_id)
                .unwrap_or(0);
            let secondary = java
                .get_str("secondary_effect")
                .map(effect_name_to_bedrock_id)
                .unwrap_or(0);
            out.put_int("primary", primary);
            out.put_int("secondary", secondary);
            copy_custom_name(java, &mut out);
        }
        "minecraft:bed" => {
            let color = java
                .get_byte("color")
                .or_else(|| {
                    state
                        .and_then(|s| color_prefix_from_block_name(s.block().name(), &["_bed"]))
                        .map(|c| c as i8)
                })
                .unwrap_or(14);
            out.insert("color", Tag::Byte(color));
        }
        "minecraft:lectern" => {
            let has_book = java.get_compound("Book").is_some();
            out.insert("hasBook", Tag::Byte(if has_book { 1 } else { 0 }));
            if has_book {
                let page = java.get_int("Page").unwrap_or(0);
                out.put_int("page", page);
                out.put_int("totalPages", (page + 1).max(1));
            }
        }
        "minecraft:jukebox" => {
            if let Some(record) = java.get_compound("RecordItem")
                && let Some(item_id) = record.get_str("id")
            {
                let mut rec = Compound::new();
                rec.put_str("Name", item_id);
                rec.insert("Count", Tag::Byte(1));
                rec.insert("Damage", Tag::Short(0));
                out.insert("RecordItem", Tag::Compound(rec));
            }
        }
        _ => {
            copy_custom_name(java, &mut out);
        }
    }

    Some(out)
}

fn java_block_entity_id_to_bedrock(java_id: &str) -> Option<&'static str> {
    let short = java_id.strip_prefix("minecraft:").unwrap_or(java_id);
    Some(match short {
        "sign" => "Sign",
        "hanging_sign" => "HangingSign",
        "chest" | "trapped_chest" | "copper_chest" => "Chest",
        "ender_chest" => "EnderChest",
        "barrel" => "Barrel",
        "shulker_box" => "ShulkerBox",
        "furnace" => "Furnace",
        "blast_furnace" => "BlastFurnace",
        "smoker" => "Smoker",
        "banner" => "Banner",
        "skull" => "Skull",
        "mob_spawner" => "MobSpawner",
        "campfire" => "Campfire",
        "enchanting_table" => "EnchantTable",
        "beacon" => "Beacon",
        "bed" => "Bed",
        "flower_pot" => "FlowerPot",
        "lectern" => "Lectern",
        "jukebox" => "Jukebox",
        "hopper" => "Hopper",
        "dispenser" => "Dispenser",
        "dropper" => "Dropper",
        "brewing_stand" => "BrewingStand",
        "bell" => "Bell",
        "conduit" => "Conduit",
        "decorated_pot" => "DecoratedPot",
        "chiseled_bookshelf" => "ChiseledBookshelf",
        "end_gateway" => "EndGateway",
        "end_portal" => "EndPortal",
        "daylight_detector" => "DaylightDetector",
        "comparator" => "Comparator",
        "command_block" => "CommandBlock",
        "structure_block" => "StructureBlock",
        "jigsaw" => "JigsawBlock",
        "beehive" => "Beehive",
        "sculk_sensor" | "calibrated_sculk_sensor" => "SculkSensor",
        "sculk_shrieker" => "SculkShrieker",
        "sculk_catalyst" => "SculkCatalyst",
        "trial_spawner" => "TrialSpawner",
        "vault" => "Vault",
        "crafter" => "Crafter",
        "brushable_block" => "BrushableBlock",
        _ => return None,
    })
}

fn copy_custom_name(java: &Compound, out: &mut Compound) {
    if let Some(tag) = java.get("CustomName") {
        let plain = extract_text_tag(tag);
        if !plain.is_empty() {
            out.put_str("CustomName", &plain);
        }
    }
}

fn convert_sign_side(side: Option<&Compound>) -> Compound {
    let mut out = Compound::new();
    let mut lines: Vec<String> = Vec::with_capacity(4);
    let mut color_argb = -16_777_216i32; // 0xFF000000 (opaque black)
    let mut glowing = 0i8;

    if let Some(s) = side {
        if let Some(Tag::List(msgs)) = s.get("messages") {
            for tag in msgs.0.iter().take(4) {
                lines.push(extract_text_tag(tag));
            }
        }
        if let Some(color_name) = s.get_str("color") {
            color_argb = dye_color_name_to_argb(color_name);
        }
        if s.get_byte("has_glowing_text").unwrap_or(0) != 0 {
            glowing = 1;
        }
    }

    // Trim trailing empty lines so Bedrock signs stay compact.
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    let text = lines.join("\n");

    out.put_str("Text", &text);
    out.put_str("TextOwner", "");
    out.put_int("SignTextColor", color_argb);
    out.insert("IgnoreLighting", Tag::Byte(glowing));
    out.insert("PersistFormatting", Tag::Byte(1));
    out.insert("HideGlowOutline", Tag::Byte(0));
    out
}

/// Extract plain text from a Java NBT text component (String, JSON string, or Compound).
fn extract_text_tag(tag: &Tag) -> String {
    match tag {
        Tag::String(s) => {
            let trimmed = s.trim();
            if trimmed.starts_with('{') && trimmed.ends_with('}') {
                // Fast extraction for simple `{"text":"..."}` JSON components without pulling serde_json.
                if let Some(val) = extract_json_text_field(trimmed) {
                    return val;
                }
            }
            if trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2 {
                return trimmed[1..trimmed.len() - 1].to_string();
            }
            s.clone()
        }
        Tag::Compound(c) => {
            let mut buf = String::new();
            if let Some(t) = c.get_str("text") {
                buf.push_str(t);
            }
            if let Some(Tag::List(extra)) = c.get("extra") {
                for item in &extra.0 {
                    buf.push_str(&extract_text_tag(item));
                }
            }
            buf
        }
        _ => String::new(),
    }
}

fn extract_json_text_field(json: &str) -> Option<String> {
    let key_pos = json.find("\"text\"")?;
    let after_key = &json[key_pos + 6..];
    let colon = after_key.find(':')?;
    let after_colon = after_key[colon + 1..].trim_start();
    if !after_colon.starts_with('"') {
        return None;
    }
    let mut out = String::new();
    let mut chars = after_colon[1..].chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                't' => out.push('\t'),
                other => out.push(other),
            },
            other => out.push(other),
        }
    }
    None
}

fn dye_color_name_to_java_id(name: &str) -> i32 {
    match name {
        "white" => 0,
        "orange" => 1,
        "magenta" => 2,
        "light_blue" => 3,
        "yellow" => 4,
        "lime" => 5,
        "pink" => 6,
        "gray" => 7,
        "light_gray" => 8,
        "cyan" => 9,
        "purple" => 10,
        "blue" => 11,
        "brown" => 12,
        "green" => 13,
        "red" => 14,
        "black" => 15,
        _ => 0,
    }
}

fn dye_color_name_to_argb(name: &str) -> i32 {
    let rgb: u32 = match name {
        "white" => 0xF0F0F0,
        "orange" => 0xEB8844,
        "magenta" => 0xC354CD,
        "light_blue" => 0x6689D3,
        "yellow" => 0xDECF2A,
        "lime" => 0x41CD34,
        "pink" => 0xD88198,
        "gray" => 0x434343,
        "light_gray" => 0xABABAB,
        "cyan" => 0x287697,
        "purple" => 0x7B2FBE,
        "blue" => 0x253192,
        "brown" => 0x51301A,
        "green" => 0x3B511A,
        "red" => 0xB3312C,
        _ => 0x000000,
    };
    (0xFF00_0000u32 | rgb) as i32
}

fn java_banner_pattern_to_bedrock_code(name: &str) -> &str {
    let short = name.strip_prefix("minecraft:").unwrap_or(name);
    match short {
        "base" => "b",
        "stripe_bottom" => "bs",
        "stripe_top" => "ts",
        "stripe_left" => "ls",
        "stripe_right" => "rs",
        "stripe_center" => "cs",
        "stripe_middle" => "ms",
        "stripe_downright" => "drs",
        "stripe_downleft" => "dls",
        "small_stripes" => "ss",
        "cross" => "cr",
        "straight_cross" => "sc",
        "diagonal_left" => "ld",
        "diagonal_up_right" => "rud",
        "diagonal_up_left" => "lud",
        "diagonal_right" => "rd",
        "half_vertical" => "vh",
        "half_vertical_right" => "vhr",
        "half_horizontal" => "hh",
        "half_horizontal_bottom" => "hhb",
        "square_bottom_left" => "bl",
        "square_bottom_right" => "br",
        "square_top_left" => "tl",
        "square_top_right" => "tr",
        "triangle_bottom" => "bt",
        "triangle_top" => "tt",
        "triangles_bottom" => "bts",
        "triangles_top" => "tts",
        "circle" => "mc",
        "rhombus" => "mr",
        "border" => "bo",
        "curly_border" => "cbo",
        "bricks" => "bri",
        "gradient" => "gra",
        "gradient_up" => "gru",
        "creeper" => "cre",
        "skull" => "sku",
        "flower" => "flo",
        "mojang" => "moj",
        "globe" => "glb",
        "piglin" => "pig",
        "flow" => "flw",
        "guster" => "gus",
        other => other,
    }
}

fn effect_name_to_bedrock_id(name: &str) -> i32 {
    let short = name.strip_prefix("minecraft:").unwrap_or(name);
    match short {
        "speed" => 1,
        "haste" => 3,
        "strength" => 5,
        "jump_boost" => 8,
        "regeneration" => 10,
        "resistance" => 11,
        _ => 0,
    }
}

// ============================================================================
// Minimal Bedrock Wire Primitives & Network LE-VarInt NBT Encoder
// ============================================================================

const TAG_END: u8 = 0;
const TAG_BYTE: u8 = 1;
const TAG_SHORT: u8 = 2;
const TAG_INT: u8 = 3;
const TAG_LONG: u8 = 4;
const TAG_FLOAT: u8 = 5;
const TAG_DOUBLE: u8 = 6;
const TAG_BYTE_ARRAY: u8 = 7;
const TAG_STRING: u8 = 8;
const TAG_LIST: u8 = 9;
const TAG_COMPOUND: u8 = 10;
const TAG_INT_ARRAY: u8 = 11;
const TAG_LONG_ARRAY: u8 = 12;

#[inline]
fn write_var_u32(out: &mut Vec<u8>, mut v: u32) {
    loop {
        if (v & !0x7F) == 0 {
            out.push(v as u8);
            return;
        }
        out.push(((v & 0x7F) as u8) | 0x80);
        v >>= 7;
    }
}

#[inline]
fn write_var_i32(out: &mut Vec<u8>, v: i32) {
    let zz = ((v << 1) ^ (v >> 31)) as u32;
    write_var_u32(out, zz);
}

#[inline]
fn write_var_u64(out: &mut Vec<u8>, mut v: u64) {
    loop {
        if (v & !0x7F) == 0 {
            out.push(v as u8);
            return;
        }
        out.push(((v & 0x7F) as u8) | 0x80);
        v >>= 7;
    }
}

#[inline]
fn write_var_i64(out: &mut Vec<u8>, v: i64) {
    let zz = ((v << 1) ^ (v >> 63)) as u64;
    write_var_u64(out, zz);
}

#[inline]
fn write_bedrock_block_pos(out: &mut Vec<u8>, pos: BlockPos) {
    // Protocol 2225 BlockPos: 3 x ZigZag VarInt32 (x, y, z).
    write_var_i32(out, pos.x);
    write_var_i32(out, pos.y);
    write_var_i32(out, pos.z);
}

#[inline]
fn read_var_u32_slice(buf: &[u8], pos: &mut usize) -> Result<u32, &'static str> {
    let mut out = 0u32;
    let mut shift = 0u32;
    loop {
        if *pos >= buf.len() {
            return Err("unexpected EOF reading VarUInt32");
        }
        let b = buf[*pos];
        *pos += 1;
        out |= u32::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return Ok(out);
        }
        shift += 7;
        if shift >= 35 {
            return Err("VarUInt32 overflow");
        }
    }
}

#[inline]
fn read_var_i32_slice(buf: &[u8], pos: &mut usize) -> Result<i32, &'static str> {
    let zz = read_var_u32_slice(buf, pos)?;
    Ok(((zz >> 1) as i32) ^ -((zz & 1) as i32))
}

#[inline]
fn write_bedrock_str(out: &mut Vec<u8>, s: &str) {
    write_var_u32(out, s.len() as u32);
    out.extend_from_slice(s.as_bytes());
}

fn nbt_tag_id(tag: &Tag) -> u8 {
    match tag {
        Tag::End => TAG_END,
        Tag::Byte(_) => TAG_BYTE,
        Tag::Short(_) => TAG_SHORT,
        Tag::Int(_) => TAG_INT,
        Tag::Long(_) => TAG_LONG,
        Tag::Float(_) => TAG_FLOAT,
        Tag::Double(_) => TAG_DOUBLE,
        Tag::ByteArray(_) => TAG_BYTE_ARRAY,
        Tag::String(_) => TAG_STRING,
        Tag::List(_) => TAG_LIST,
        Tag::Compound(_) => TAG_COMPOUND,
        Tag::IntArray(_) => TAG_INT_ARRAY,
        Tag::LongArray(_) => TAG_LONG_ARRAY,
    }
}

/// Write a root named `Compound` in **Bedrock Network LE-VarInt NBT** format.
pub fn write_bedrock_network_nbt_compound(out: &mut Vec<u8>, root_name: &str, c: &Compound) {
    out.push(TAG_COMPOUND);
    write_bedrock_str(out, root_name);
    write_nbt_compound_body(out, c);
}

fn write_nbt_compound_body(out: &mut Vec<u8>, c: &Compound) {
    for (k, v) in c.iter() {
        out.push(nbt_tag_id(v));
        write_bedrock_str(out, k);
        write_nbt_tag_payload(out, v);
    }
    out.push(TAG_END);
}

fn write_nbt_tag_payload(out: &mut Vec<u8>, tag: &Tag) {
    match tag {
        Tag::End => {}
        Tag::Byte(v) => out.push(*v as u8),
        Tag::Short(v) => out.extend_from_slice(&v.to_le_bytes()),
        Tag::Int(v) => write_var_i32(out, *v),
        Tag::Long(v) => write_var_i64(out, *v),
        Tag::Float(v) => out.extend_from_slice(&v.to_le_bytes()),
        Tag::Double(v) => out.extend_from_slice(&v.to_le_bytes()),
        Tag::ByteArray(arr) => {
            write_var_i32(out, arr.len() as i32);
            for &b in arr {
                out.push(b as u8);
            }
        }
        Tag::String(s) => write_bedrock_str(out, s),
        Tag::List(items) => {
            let elem_id = items.0.first().map_or(TAG_END, nbt_tag_id);
            out.push(elem_id);
            write_var_i32(out, items.0.len() as i32);
            for item in &items.0 {
                write_nbt_tag_payload(out, item);
            }
        }
        Tag::Compound(c) => write_nbt_compound_body(out, c),
        Tag::IntArray(arr) => {
            write_var_i32(out, arr.len() as i32);
            for &v in arr {
                write_var_i32(out, v);
            }
        }
        Tag::LongArray(arr) => {
            write_var_i32(out, arr.len() as i32);
            for &v in arr {
                write_var_i64(out, v);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::{Chunk, HeightRange};
    use mc_data::block::Block;

    struct TestMapper {
        air: u32,
        water: u32,
        waterlogged_state: u16,
    }

    impl TestMapper {
        fn new(waterlogged_state: u16) -> Self {
            Self {
                air: 100,
                water: 200,
                waterlogged_state,
            }
        }
    }

    impl BedrockWorldMapper for TestMapper {
        fn map_block_state(&self, java_state: BlockState) -> (u32, bool) {
            if java_state == BlockState::AIR {
                (self.air, false)
            } else if java_state.0 == self.waterlogged_state {
                (5000 + u32::from(java_state.0), true)
            } else {
                (1000 + u32::from(java_state.0), false)
            }
        }

        fn map_biome(&self, java_biome_id: u32) -> u32 {
            java_biome_id + 10
        }

        fn air_runtime_id(&self) -> u32 {
            self.air
        }

        fn water_runtime_id(&self) -> u32 {
            self.water
        }
    }

    struct Cursor<'a> {
        buf: &'a [u8],
        pos: usize,
    }

    impl<'a> Cursor<'a> {
        fn new(buf: &'a [u8]) -> Self {
            Self { buf, pos: 0 }
        }
        fn remaining(&self) -> usize {
            self.buf.len() - self.pos
        }
        fn read_u8(&mut self) -> u8 {
            let b = self.buf[self.pos];
            self.pos += 1;
            b
        }
        fn read_i8(&mut self) -> i8 {
            self.read_u8() as i8
        }
        fn read_i16_le(&mut self) -> i16 {
            let v = i16::from_le_bytes([self.buf[self.pos], self.buf[self.pos + 1]]);
            self.pos += 2;
            v
        }
        fn read_u32_le(&mut self) -> u32 {
            let v = u32::from_le_bytes([
                self.buf[self.pos],
                self.buf[self.pos + 1],
                self.buf[self.pos + 2],
                self.buf[self.pos + 3],
            ]);
            self.pos += 4;
            v
        }
        fn read_f32_le(&mut self) -> f32 {
            f32::from_bits(self.read_u32_le())
        }
        fn read_var_u32(&mut self) -> u32 {
            let mut out = 0u32;
            let mut shift = 0;
            loop {
                let b = self.read_u8();
                out |= u32::from(b & 0x7F) << shift;
                if (b & 0x80) == 0 {
                    return out;
                }
                shift += 7;
            }
        }
        fn read_var_i32(&mut self) -> i32 {
            let zz = self.read_var_u32();
            ((zz >> 1) as i32) ^ -((zz & 1) as i32)
        }
        fn read_var_u64(&mut self) -> u64 {
            let mut out = 0u64;
            let mut shift = 0;
            loop {
                let b = self.read_u8();
                out |= u64::from(b & 0x7F) << shift;
                if (b & 0x80) == 0 {
                    return out;
                }
                shift += 7;
            }
        }
        fn read_var_i64(&mut self) -> i64 {
            let zz = self.read_var_u64();
            ((zz >> 1) as i64) ^ -((zz & 1) as i64)
        }
        fn read_str(&mut self) -> String {
            let len = self.read_var_u32() as usize;
            let s = std::str::from_utf8(&self.buf[self.pos..self.pos + len])
                .unwrap()
                .to_string();
            self.pos += len;
            s
        }
        fn read_paletted_storage(&mut self) -> Vec<u32> {
            let header = self.read_u8();
            assert_eq!(header & 1, 1, "expected network runtime palette flag");
            let bpb = header >> 1;
            if bpb == 0 {
                let single = self.read_var_i32() as u32;
                return vec![single; SECTION_SIZE];
            }
            let bpb_usize = usize::from(bpb);
            let per_word = 32 / bpb_usize;
            let word_count = SECTION_SIZE.div_ceil(per_word);
            let mask = (1u32 << bpb_usize) - 1;
            let mut indices = Vec::with_capacity(SECTION_SIZE);
            for _ in 0..word_count {
                let word = self.read_u32_le();
                for slot in 0..per_word {
                    if indices.len() >= SECTION_SIZE {
                        break;
                    }
                    indices.push(((word >> (slot * bpb_usize)) & mask) as usize);
                }
            }
            let pal_len = self.read_var_i32() as usize;
            let mut palette = Vec::with_capacity(pal_len);
            for _ in 0..pal_len {
                palette.push(self.read_var_i32() as u32);
            }
            indices.into_iter().map(|i| palette[i]).collect()
        }
        fn read_nbt_compound(&mut self) -> Compound {
            let tid = self.read_u8();
            assert_eq!(tid, TAG_COMPOUND);
            let _name = self.read_str();
            self.read_nbt_compound_body()
        }
        fn read_nbt_compound_body(&mut self) -> Compound {
            let mut c = Compound::new();
            loop {
                let tid = self.read_u8();
                if tid == TAG_END {
                    break;
                }
                let key = self.read_str();
                let val = self.read_nbt_payload(tid);
                c.insert(key, val);
            }
            c
        }
        fn read_nbt_payload(&mut self, tid: u8) -> Tag {
            match tid {
                TAG_BYTE => Tag::Byte(self.read_i8()),
                TAG_SHORT => Tag::Short(self.read_i16_le()),
                TAG_INT => Tag::Int(self.read_var_i32()),
                TAG_LONG => Tag::Long(self.read_var_i64()),
                TAG_FLOAT => Tag::Float(self.read_f32_le()),
                TAG_STRING => Tag::String(self.read_str()),
                TAG_LIST => {
                    let elem = self.read_u8();
                    let len = self.read_var_i32() as usize;
                    let mut items = Vec::with_capacity(len);
                    for _ in 0..len {
                        items.push(self.read_nbt_payload(elem));
                    }
                    Tag::List(List(items))
                }
                TAG_COMPOUND => Tag::Compound(self.read_nbt_compound_body()),
                other => panic!("unexpected NBT tag {other}"),
            }
        }
    }

    #[test]
    fn empty_chunk_trims_all_subchunks_and_writes_biomes_and_border() {
        let chunk = Chunk::new(ChunkPos::new(0, 0), HeightRange::OVERWORLD);
        let mapper = TestMapper::new(u16::MAX);
        let encoded = encode_bedrock_chunk_payload(chunk.packet_parts(), &mapper, None, -4, 24);
        assert_eq!(encoded.sub_chunk_count, 0);

        let mut c = Cursor::new(&encoded.payload);
        // 24 single-valued biome sections
        let expected_biome = mapper.map_biome(crate::biome_plains() as u32);
        for _ in 0..24 {
            let b = c.read_paletted_storage();
            assert_eq!(b[0], expected_biome);
        }
        assert_eq!(c.read_u8(), 0x00, "border block count");
        assert_eq!(c.remaining(), 0);
    }

    #[test]
    fn yzx_to_xzy_coordinate_mapping_and_trailing_air_trimming() {
        let mut chunk = Chunk::new(ChunkPos::new(0, 0), HeightRange::OVERWORLD);
        let stone = BlockState::from_id(1).unwrap();
        let grass = Block::from_name("minecraft:grass_block")
            .unwrap()
            .default_state();
        // Place blocks in section y = -4 (world y = -64..-49) and section y = -3 (world y = -48..-33).
        // Distinct (x, y, z) so any axis swap fails immediately.
        chunk.set_block(BlockPos::new(2, -64 + 5, 11), stone);
        chunk.set_block(BlockPos::new(13, -48 + 3, 7), grass);

        let mapper = TestMapper::new(u16::MAX);
        let encoded = encode_bedrock_chunk_payload(chunk.packet_parts(), &mapper, None, -4, 24);
        // Only sections -4 and -3 should be emitted (22 trailing air sections trimmed).
        assert_eq!(encoded.sub_chunk_count, 2);

        let mut c = Cursor::new(&encoded.payload);
        // Subchunk 0: sub_y = -4, 1 storage layer (not waterlogged)
        assert_eq!(c.read_u8(), 9);
        assert_eq!(c.read_u8(), 1);
        assert_eq!(c.read_i8(), -4);
        let l0 = c.read_paletted_storage();
        assert_eq!(l0[(2 << 8) | (11 << 4) | 5], mapper.map_block_state(stone).0);
        assert_eq!(l0[(5 << 8) | (2 << 4) | 11], mapper.air_runtime_id());

        // Subchunk 1: sub_y = -3, 1 storage layer
        assert_eq!(c.read_u8(), 9);
        assert_eq!(c.read_u8(), 1);
        assert_eq!(c.read_i8(), -3);
        let l1 = c.read_paletted_storage();
        assert_eq!(l1[(13 << 8) | (7 << 4) | 3], mapper.map_block_state(grass).0);
    }

    #[test]
    fn waterlogging_emits_layer1_only_for_waterlogged_subchunks() {
        let mut chunk = Chunk::new(ChunkPos::new(0, 0), HeightRange::OVERWORLD);
        let stone = BlockState::from_id(1).unwrap();
        let slab = Block::from_name("minecraft:oak_slab")
            .unwrap()
            .default_state()
            .with_property("waterlogged", "true")
            .unwrap();

        // Section 0 (sub_y = -4): only stone -> 1 layer
        chunk.set_block(BlockPos::new(1, -64, 1), stone);
        // Section 1 (sub_y = -3): waterlogged slab at (4, 2, 9) -> 2 layers
        chunk.set_block(BlockPos::new(4, -48 + 2, 9), slab);

        let mapper = TestMapper::new(slab.0);
        let encoded = encode_bedrock_chunk_payload(chunk.packet_parts(), &mapper, None, -4, 24);
        assert_eq!(encoded.sub_chunk_count, 2);

        let mut c = Cursor::new(&encoded.payload);
        // Section -4: num_storages == 1
        assert_eq!(c.read_u8(), 9);
        assert_eq!(c.read_u8(), 1);
        assert_eq!(c.read_i8(), -4);
        let _ = c.read_paletted_storage();

        // Section -3: num_storages == 2
        assert_eq!(c.read_u8(), 9);
        assert_eq!(c.read_u8(), 2);
        assert_eq!(c.read_i8(), -3);
        let base = c.read_paletted_storage();
        let water_layer = c.read_paletted_storage();
        let idx = (4 << 8) | (9 << 4) | 2;
        assert_eq!(base[idx], mapper.map_block_state(slab).0);
        assert_eq!(water_layer[idx], mapper.water_runtime_id());
        assert_eq!(water_layer[0], mapper.air_runtime_id());
    }

    #[test]
    fn multi_biome_3d_section_encodes_block_accurate_xzy() {
        let mut chunk = Chunk::new(ChunkPos::new(0, 0), HeightRange::OVERWORLD);
        // Materialize section 0 and set a 4x4x4 region x=4..8, y=8..12, z=12..16 to biome id 5,
        // plus a single block at (1, 2, 3) to biome id 9.
        let mut sec = Section::empty();
        for x in 4..8 {
            for y in 8..12 {
                for z in 12..16 {
                    sec.biomes.set(x, y, z, 5);
                }
            }
        }
        sec.biomes.set(1, 2, 3, 9);
        chunk.sections[0] = Some(Arc::new(sec));

        let mapper = TestMapper::new(u16::MAX);
        let encoded = encode_bedrock_chunk_payload(chunk.packet_parts(), &mapper, None, -4, 24);
        assert_eq!(encoded.sub_chunk_count, 0);

        let mut c = Cursor::new(&encoded.payload);
        let b0 = c.read_paletted_storage();
        // Every block in x=4..8, y=8..12, z=12..16 must have mapped biome 5.
        assert_eq!(b0[(4 << 8) | (12 << 4) | 8], mapper.map_biome(5));
        assert_eq!(b0[(7 << 8) | (15 << 4) | 11], mapper.map_biome(5));
        // Block-accurate single entry at (1, 2, 3) must map to biome 9, while adjacent (2, 2, 3) stays plains.
        assert_eq!(b0[(1 << 8) | (3 << 4) | 2], mapper.map_biome(9));
        assert_eq!(b0[(2 << 8) | (3 << 4) | 2], mapper.map_biome(crate::biome_plains() as u32));
        // Outside painted regions must be default plains.
        assert_eq!(b0[0], mapper.map_biome(crate::biome_plains() as u32));
    }

    #[test]
    fn obfuscator_hook_masks_blocks_before_bedrock_mapping() {
        let mut chunk = Chunk::new(ChunkPos::new(0, 0), HeightRange::OVERWORLD);
        let diamond_ore = Block::from_name("minecraft:diamond_ore")
            .unwrap()
            .default_state();
        let stone = Block::from_name("minecraft:stone").unwrap().default_state();
        chunk.set_block(BlockPos::new(3, -60, 4), diamond_ore);

        let obf = move |sections: &[Option<Arc<Section>>], idx: usize, yzx: &mut [u16; SECTION_SIZE]| {
            let Some(sec) = sections[idx].as_deref() else {
                return false;
            };
            for i in 0..SECTION_SIZE {
                let st = sec.get_block_index(i);
                yzx[i] = if st == diamond_ore { stone.0 } else { st.0 };
            }
            true
        };
        let mapper = TestMapper::new(u16::MAX);
        let encoded = encode_bedrock_chunk_payload(chunk.packet_parts(), &mapper, Some(&obf), -4, 24);
        assert_eq!(encoded.sub_chunk_count, 1);

        let mut c = Cursor::new(&encoded.payload);
        assert_eq!(c.read_u8(), 9);
        assert_eq!(c.read_u8(), 1);
        assert_eq!(c.read_i8(), -4);
        let blocks = c.read_paletted_storage();
        assert_eq!(blocks[(3 << 8) | (4 << 4) | 4], mapper.map_block_state(stone).0);
    }

    #[test]
    fn block_entities_convert_to_bedrock_le_nbt_and_level_chunk_body_wraps_cleanly() {
        let mut chunk = Chunk::new(ChunkPos::new(2, -3), HeightRange::OVERWORLD);

        // 1. Sign with front + back text
        let mut front = Compound::new();
        front.insert(
            "messages",
            Tag::List(List(vec![
                Tag::String("{\"text\":\"Hello\"}".into()),
                Tag::String("Bedrock".into()),
                Tag::String("".into()),
                Tag::String("".into()),
            ])),
        );
        front.put_str("color", "red");
        front.insert("has_glowing_text", Tag::Byte(1));
        let mut sign = Compound::new();
        sign.put_str("id", "minecraft:sign");
        sign.insert("front_text", Tag::Compound(front));
        sign.insert("is_waxed", Tag::Byte(1));

        // 2. Chest
        let mut chest = Compound::new();
        chest.put_str("id", "minecraft:chest");
        chest.put_str("CustomName", "{\"text\":\"Loot\"}");

        // 3. Banner
        let mut pat = Compound::new();
        pat.put_str("pattern", "minecraft:creeper");
        pat.put_str("color", "red");
        let mut banner = Compound::new();
        banner.put_str("id", "minecraft:banner");
        banner.insert("patterns", Tag::List(List(vec![Tag::Compound(pat)])));

        // 4. Skull
        let mut skull = Compound::new();
        skull.put_str("id", "minecraft:skull");
        skull.insert("SkullType", Tag::Byte(4));

        // 5. Mob spawner
        let mut spawner_entity = Compound::new();
        spawner_entity.put_str("id", "minecraft:zombie");
        let mut spawn_data = Compound::new();
        spawn_data.insert("entity", Tag::Compound(spawner_entity));
        let mut spawner = Compound::new();
        spawner.put_str("id", "minecraft:mob_spawner");
        spawner.insert("SpawnData", Tag::Compound(spawn_data));

        chunk.block_entities = vec![
            (BlockPos::new(32, 64, -48), sign),
            (BlockPos::new(33, 64, -48), chest),
            (BlockPos::new(34, 64, -48), banner),
            (BlockPos::new(35, 64, -48), skull),
            (BlockPos::new(36, 64, -48), spawner),
        ]
        .into();

        let mapper = TestMapper::new(u16::MAX);
        let body = frame_bedrock_chunk_packet(
            ChunkPos::new(2, -3),
            0,
            chunk.packet_parts(),
            &mapper,
            None,
        );

        let mut c = Cursor::new(&body);
        assert_eq!(c.read_var_i32(), 2); // cx
        assert_eq!(c.read_var_i32(), -3); // cz
        assert_eq!(c.read_var_i32(), 0); // dimension (Overworld)
        assert_eq!(c.read_var_u32(), 0); // sub_chunk_count
        assert_eq!(c.read_u8(), 0); // SubChunkLimit = None
        assert_eq!(c.read_u8(), 0); // cache_enabled = false
        assert_eq!(c.read_var_u32(), 0); // BlobHashes count = 0
        let payload_len = c.read_var_u32() as usize;
        assert_eq!(payload_len + 1, c.remaining()); // +1 for trailing ClientBiomeUpdate bool

        // Skip 24 biomes + border byte
        for _ in 0..24 {
            let _ = c.read_paletted_storage();
        }
        assert_eq!(c.read_u8(), 0x00);

        // Read all 5 converted block entities in Bedrock Network LE-NBT
        let be_sign = c.read_nbt_compound();
        assert_eq!(be_sign.get_str("id"), Some("Sign"));
        assert_eq!(be_sign.get_byte("IsWaxed"), Some(1));
        let ftext = be_sign.get_compound("FrontText").unwrap();
        assert_eq!(ftext.get_str("Text"), Some("Hello\nBedrock"));
        assert_eq!(ftext.get_byte("IgnoreLighting"), Some(1));

        let be_chest = c.read_nbt_compound();
        assert_eq!(be_chest.get_str("id"), Some("Chest"));
        assert_eq!(be_chest.get_str("CustomName"), Some("Loot"));

        let be_banner = c.read_nbt_compound();
        assert_eq!(be_banner.get_str("id"), Some("Banner"));
        let Tag::List(pats) = be_banner.get("Patterns").unwrap() else {
            panic!("expected Patterns list");
        };
        let Tag::Compound(p0) = &pats.0[0] else {
            panic!("expected pattern compound");
        };
        assert_eq!(p0.get_str("Pattern"), Some("cre"));
        assert_eq!(p0.get_int("Color"), Some(1)); // 15 - 14 (red)

        let be_skull = c.read_nbt_compound();
        assert_eq!(be_skull.get_str("id"), Some("Skull"));
        assert_eq!(be_skull.get_byte("SkullType"), Some(4));

        let be_spawner = c.read_nbt_compound();
        assert_eq!(be_spawner.get_str("id"), Some("MobSpawner"));
        assert_eq!(be_spawner.get_str("EntityIdentifier"), Some("minecraft:zombie"));

        assert_eq!(c.read_u8(), 0); // ClientBiomeUpdate = false
        assert_eq!(c.remaining(), 0);
    }

    #[test]
    fn subchunk_request_mode_and_subchunk_packet_encode_decode_protocol_2225() {
        let mut chunk = Chunk::new(ChunkPos::new(1, -2), HeightRange::OVERWORLD);
        let stone = BlockState::from_id(1).unwrap();
        chunk.set_block(BlockPos::new(16 + 3, -64 + 5, -32 + 7), stone);

        let mapper = TestMapper::new(u16::MAX);
        // 1. LevelChunk in subchunk-request mode (SubChunkCount = 0, SubChunkLimit = Some(24))
        let lc_body = encode_bedrock_level_chunk_subchunk_mode(
            1,
            -2,
            0,
            chunk.packet_parts(),
            &mapper,
            24,
            24,
        );
        let mut c = Cursor::new(&lc_body);
        assert_eq!(c.read_var_i32(), 1);
        assert_eq!(c.read_var_i32(), -2);
        assert_eq!(c.read_var_i32(), 0);
        assert_eq!(c.read_var_u32(), 0); // SubChunkCount = 0
        assert_eq!(c.read_u8(), 1); // SubChunkLimit = Some
        assert_eq!(c.read_var_i32(), 24);
        assert_eq!(c.read_u8(), 0); // CacheEnabled = false
        assert_eq!(c.read_var_u32(), 0); // BlobHashes = 0
        let payload_len = c.read_var_u32() as usize;
        assert_eq!(payload_len + 1, c.remaining());
        for _ in 0..24 {
            let _ = c.read_paletted_storage();
        }
        assert_eq!(c.read_u8(), 0x00); // border
        assert_eq!(c.read_u8(), 0x00); // ClientBiomeUpdate = false
        assert_eq!(c.remaining(), 0);

        // 2. Decode SubChunkRequest (0xAF) in protocol 2225 format
        let mut req_buf = Vec::new();
        write_var_i32(&mut req_buf, 0); // dimension
        write_var_u32(&mut req_buf, 2); // 2 offsets
        req_buf.extend_from_slice(&[0u8, 0u8, 0u8]); // offset (0, 0, 0) -> sub_y = -4
        req_buf.extend_from_slice(&[0u8, 1u8, 0u8]); // offset (0, 1, 0) -> sub_y = -3 (all air)
        req_buf.extend_from_slice(&1i32.to_le_bytes());
        req_buf.extend_from_slice(&(-4i32).to_le_bytes());
        req_buf.extend_from_slice(&(-2i32).to_le_bytes());
        let req = decode_bedrock_subchunk_request(&req_buf).expect("decode SubChunkRequest");
        assert_eq!(req.dimension, 0);
        assert_eq!(req.center, [1, -4, -2]);
        assert_eq!(req.offsets, vec![[0, 0, 0], [0, 1, 0]]);

        // 3. Encode SubChunk (0xAE) response entries
        let e0 = encode_bedrock_subchunk_entry(chunk.packet_parts(), -4, [0, 0, 0], &mapper, None);
        let e1 = encode_bedrock_subchunk_entry(chunk.packet_parts(), -3, [0, 1, 0], &mapper, None);
        let e_oob = encode_bedrock_subchunk_entry(chunk.packet_parts(), 50, [0, 54, 0], &mapper, None);
        assert_eq!(e0.result, SUB_CHUNK_RESULT_SUCCESS);
        assert!(e0.payload.is_some());
        assert_eq!(e1.result, SUB_CHUNK_RESULT_SUCCESS_ALL_AIR);
        assert!(e1.payload.is_none());
        assert_eq!(e_oob.result, SUB_CHUNK_RESULT_INDEX_OUT_OF_BOUNDS);

        let sc_body = encode_bedrock_subchunk_packet_body(0, [1, -4, -2], &[e0, e1]);
        let mut sc = Cursor::new(&sc_body);
        assert_eq!(sc.read_u8(), 0); // CacheEnabled = false
        assert_eq!(sc.read_var_i32(), 0); // Dimension
        assert_eq!(sc.read_u32_le() as i32, 1);
        assert_eq!(sc.read_u32_le() as i32, -4);
        assert_eq!(sc.read_u32_le() as i32, -2);
        assert_eq!(sc.read_var_u32(), 2); // 2 entries
        // Entry 0
        assert_eq!([sc.read_i8(), sc.read_i8(), sc.read_i8()], [0, 0, 0]);
        assert_eq!(sc.read_u8(), SUB_CHUNK_RESULT_SUCCESS);
        assert_eq!(sc.read_u8(), 1); // RawPayload = Some
        let p0_len = sc.read_var_u32() as usize;
        let p0_start = sc.pos;
        assert_eq!(sc.read_u8(), 9); // v9
        assert_eq!(sc.read_u8(), 1); // 1 layer
        assert_eq!(sc.read_i8(), -4);
        let l0 = sc.read_paletted_storage();
        assert_eq!(l0[(3 << 8) | (7 << 4) | 5], mapper.map_block_state(stone).0);
        assert_eq!(sc.pos - p0_start, p0_len);
        assert_eq!(sc.read_u8(), HEIGHT_MAP_NONE);
        assert_eq!(sc.read_u8(), 0); // HeightMapData = None
        assert_eq!(sc.read_u8(), HEIGHT_MAP_NONE);
        assert_eq!(sc.read_u8(), 0); // RenderHeightMapData = None
        assert_eq!(sc.read_u8(), 0); // BlobHash = None
        // Entry 1 (all air)
        assert_eq!([sc.read_i8(), sc.read_i8(), sc.read_i8()], [0, 1, 0]);
        assert_eq!(sc.read_u8(), SUB_CHUNK_RESULT_SUCCESS_ALL_AIR);
        assert_eq!(sc.read_u8(), 0); // RawPayload = None
        assert_eq!(sc.read_u8(), HEIGHT_MAP_NONE);
        assert_eq!(sc.read_u8(), 0);
        assert_eq!(sc.read_u8(), HEIGHT_MAP_NONE);
        assert_eq!(sc.read_u8(), 0);
        assert_eq!(sc.read_u8(), 0);
        assert_eq!(sc.remaining(), 0);
    }

    #[test]
    fn live_block_update_encoders_match_protocol_2225() {
        let slab = Block::from_name("minecraft:oak_slab")
            .unwrap()
            .default_state()
            .with_property("waterlogged", "true")
            .unwrap();
        let stone = BlockState::from_id(1).unwrap();
        let mapper = TestMapper::new(slab.0);
        let flags = BLOCK_UPDATE_NEIGHBOURS | BLOCK_UPDATE_NETWORK;

        // 1. UpdateBlock (0x15) pair for waterlogged block at negative Y
        let pos = BlockPos::new(-12, -32, 45);
        let (b0, b1) = encode_bedrock_update_block_pair(pos, slab, &mapper, flags);
        let mut c0 = Cursor::new(&b0);
        assert_eq!(c0.read_var_i32(), -12);
        assert_eq!(c0.read_var_i32(), -32);
        assert_eq!(c0.read_var_i32(), 45);
        assert_eq!(c0.read_var_u32(), mapper.map_block_state(slab).0);
        assert_eq!(c0.read_var_u32(), flags);
        assert_eq!(c0.read_var_u32(), 0); // layer 0
        assert_eq!(c0.remaining(), 0);

        let mut c1 = Cursor::new(&b1);
        assert_eq!(c1.read_var_i32(), -12);
        assert_eq!(c1.read_var_i32(), -32);
        assert_eq!(c1.read_var_i32(), 45);
        assert_eq!(c1.read_var_u32(), mapper.water_runtime_id());
        assert_eq!(c1.read_var_u32(), flags);
        assert_eq!(c1.read_var_u32(), 1); // layer 1
        assert_eq!(c1.remaining(), 0);

        // 2. UpdateSubChunkBlocks (0xAC)
        let origin = BlockPos::new(-16, -32, 32);
        let batch = encode_bedrock_update_subchunk_blocks(
            origin,
            &[
                BedrockBlockChange { pos, java_state: slab },
                BedrockBlockChange { pos: BlockPos::new(-11, -31, 44), java_state: stone },
            ],
            &mapper,
            flags,
        );
        let mut cb = Cursor::new(&batch);
        assert_eq!(cb.read_var_i32(), -16);
        assert_eq!(cb.read_var_i32(), -32);
        assert_eq!(cb.read_var_i32(), 32);
        assert_eq!(cb.read_var_u32(), 2); // 2 layer-0 entries
        assert_eq!(cb.read_var_i32(), -12);
        assert_eq!(cb.read_var_i32(), -32);
        assert_eq!(cb.read_var_i32(), 45);
        assert_eq!(cb.read_var_u32(), mapper.map_block_state(slab).0);
        assert_eq!(cb.read_var_u32(), flags);
        assert_eq!(cb.read_var_u64(), 0);
        assert_eq!(cb.read_var_u32(), 0);
        assert_eq!(cb.read_var_i32(), -11);
        assert_eq!(cb.read_var_i32(), -31);
        assert_eq!(cb.read_var_i32(), 44);
        assert_eq!(cb.read_var_u32(), mapper.map_block_state(stone).0);
        assert_eq!(cb.read_var_u32(), flags);
        assert_eq!(cb.read_var_u64(), 0);
        assert_eq!(cb.read_var_u32(), 0);
        assert_eq!(cb.read_var_u32(), 2); // 2 layer-1 entries (water + air clear)
        let _ = (cb.read_var_i32(), cb.read_var_i32(), cb.read_var_i32());
        assert_eq!(cb.read_var_u32(), mapper.water_runtime_id());
        let _ = (cb.read_var_u32(), cb.read_var_u64(), cb.read_var_u32());
        let _ = (cb.read_var_i32(), cb.read_var_i32(), cb.read_var_i32());
        assert_eq!(cb.read_var_u32(), mapper.air_runtime_id());
        let _ = (cb.read_var_u32(), cb.read_var_u64(), cb.read_var_u32());
        assert_eq!(cb.remaining(), 0);

        // 3. BlockEntityData (0x38)
        let mut chest = Compound::new();
        chest.put_str("id", "minecraft:chest");
        chest.put_str("CustomName", "Stash");
        let be_pkt = encode_bedrock_block_entity_data(pos, &chest).expect("chest BE packet");
        let mut cbe = Cursor::new(&be_pkt);
        assert_eq!(cbe.read_var_i32(), -12);
        assert_eq!(cbe.read_var_i32(), -32);
        assert_eq!(cbe.read_var_i32(), 45);
        let be_tag = cbe.read_nbt_compound();
        assert_eq!(be_tag.get_str("id"), Some("Chest"));
        assert_eq!(be_tag.get_str("CustomName"), Some("Stash"));
        assert_eq!(cbe.remaining(), 0);
    }

    #[test]
    fn v9_subchunk_entry_with_waterlogged_and_multi_blocks_decodes_cleanly() {
        let mut chunk = Chunk::new(ChunkPos::new(0, 0), HeightRange::OVERWORLD);
        let stone = BlockState::from_id(1).unwrap();
        let grass = Block::from_name("minecraft:grass_block")
            .unwrap()
            .default_state();
        let stairs = Block::from_name("minecraft:oak_stairs")
            .unwrap()
            .default_state()
            .with_property("waterlogged", "true")
            .unwrap();

        // Populate section sub_y = 4 (world y = 64..79) with stone, grass, and waterlogged oak_stairs.
        chunk.set_block(BlockPos::new(0, 64, 0), stone);
        chunk.set_block(BlockPos::new(1, 64, 0), grass);
        chunk.set_block(BlockPos::new(2, 64, 0), stairs);

        let mapper = TestMapper::new(stairs.0);

        // 1. SubChunk (0xAE) entry for sub_y = 4 must be SUCCESS with 2 storage layers (Layer 0 + Layer 1 waterlogging).
        let entry = encode_bedrock_subchunk_entry(chunk.packet_parts(), 4, [0, 0, 0], &mapper, None);
        assert_eq!(entry.result, SUB_CHUNK_RESULT_SUCCESS);
        let raw = entry.payload.as_ref().expect("non-air subchunk payload");
        assert_eq!(raw[0], 9, "v9 header");
        assert_eq!(raw[1], 2, "2 storage layers for waterlogged subchunk");
        assert_eq!(raw[2] as i8, 4, "sub_y = 4");

        let mut c = Cursor::new(raw);
        assert_eq!(c.read_u8(), 9);
        assert_eq!(c.read_u8(), 2);
        assert_eq!(c.read_i8(), 4);
        let l0 = c.read_paletted_storage();
        let l1 = c.read_paletted_storage();
        assert_eq!(c.remaining(), 0);
        assert_eq!(l0[(0 << 8) | (0 << 4) | 0], mapper.map_block_state(stone).0);
        assert_eq!(l0[(1 << 8) | (0 << 4) | 0], mapper.map_block_state(grass).0);
        assert_eq!(l0[(2 << 8) | (0 << 4) | 0], mapper.map_block_state(stairs).0);
        assert_eq!(l1[(2 << 8) | (0 << 4) | 0], mapper.water_runtime_id());
        assert_eq!(l1[(0 << 8) | (0 << 4) | 0], mapper.air_runtime_id());

        // 2. Full LevelChunk payload must start with v9 (sub_y = -4..=4 -> 9 subchunks, trailing trimmed).
        let lc = encode_bedrock_chunk_payload(chunk.packet_parts(), &mapper, None, -4, 24);
        assert_eq!(lc.sub_chunk_count, 9);
        assert_eq!(lc.payload[0], 9);
    }

    #[test]
    fn double_chest_chunk_and_subchunk_emit_pairx_pairz_pairlead_and_single_chest_omits_them() {
        let mut chunk = Chunk::new(ChunkPos::new(0, 0), HeightRange::OVERWORLD);
        let chest_block = Block::from_name("minecraft:chest").unwrap();

        // Single chest at (1, 64, 1) facing north -> must NOT emit pairx/pairz/pairlead.
        let single_pos = BlockPos::new(1, 64, 1);
        let single_st = chest_block
            .default_state()
            .with_property("facing", "north")
            .unwrap()
            .with_property("type", "single")
            .unwrap();
        chunk.set_block(single_pos, single_st);
        let mut single_be = Compound::new();
        single_be.put_str("id", "minecraft:chest");
        single_be.put_str("CustomName", "Single");
        chunk.set_block_entity(single_pos, single_be);

        // Double chest facing north: left at (4, 64, 4), right at (5, 64, 4).
        let left_pos = BlockPos::new(4, 64, 4);
        let right_pos = BlockPos::new(5, 64, 4);
        let left_st = chest_block
            .default_state()
            .with_property("facing", "north")
            .unwrap()
            .with_property("type", "left")
            .unwrap();
        let right_st = chest_block
            .default_state()
            .with_property("facing", "north")
            .unwrap()
            .with_property("type", "right")
            .unwrap();
        chunk.set_block(left_pos, left_st);
        chunk.set_block(right_pos, right_st);
        for pos in [left_pos, right_pos] {
            let mut be = Compound::new();
            be.put_str("id", "minecraft:chest");
            chunk.set_block_entity(pos, be);
        }

        // Verify chest_double_pair across all 4 horizontal facings (reciprocity + pairlead).
        for (facing, expected_left_delta) in [
            ("north", (1, 0)),
            ("south", (-1, 0)),
            ("east", (0, 1)),
            ("west", (0, -1)),
        ] {
            let l_st = chest_block
                .default_state()
                .with_property("facing", facing)
                .unwrap()
                .with_property("type", "left")
                .unwrap();
            let r_st = chest_block
                .default_state()
                .with_property("facing", facing)
                .unwrap()
                .with_property("type", "right")
                .unwrap();
            let p_l = BlockPos::new(10, 64, 10);
            let p_r = BlockPos::new(10 + expected_left_delta.0, 64, 10 + expected_left_delta.1);
            assert_eq!(chest_double_pair(p_l, l_st), Some((p_r.x, p_r.z, false)));
            assert_eq!(chest_double_pair(p_r, r_st), Some((p_l.x, p_l.z, true)));
        }

        // Verify SubChunk (0xAE) entry at sub_y = 4 embeds all 3 chest BEs with exact pairing tags.
        let mapper = TestMapper::new(u16::MAX);
        let entry = encode_bedrock_subchunk_entry(chunk.packet_parts(), 4, [0, 0, 0], &mapper, None);
        assert_eq!(entry.result, SUB_CHUNK_RESULT_SUCCESS);
        let raw = entry.payload.as_ref().unwrap();
        let mut c = Cursor::new(raw);
        assert_eq!(c.read_u8(), 9);
        let num_layers = c.read_u8();
        assert_eq!(c.read_i8(), 4);
        for _ in 0..num_layers {
            let _ = c.read_paletted_storage();
        }
        let mut tags = Vec::new();
        while c.remaining() > 0 {
            tags.push(c.read_nbt_compound());
        }
        assert_eq!(tags.len(), 3);
        let by_pos = |x: i32, z: i32| {
            tags.iter()
                .find(|t| t.get_int("x") == Some(x) && t.get_int("z") == Some(z))
                .expect("expected chest BE at pos")
        };
        let t_single = by_pos(1, 1);
        assert_eq!(t_single.get_str("id"), Some("Chest"));
        assert_eq!(t_single.get_str("CustomName"), Some("Single"));
        assert!(t_single.get("pairx").is_none());
        assert!(t_single.get("pairz").is_none());
        assert!(t_single.get("pairlead").is_none());

        let t_left = by_pos(4, 4);
        assert_eq!(t_left.get_int("pairx"), Some(5));
        assert_eq!(t_left.get_int("pairz"), Some(4));
        assert_eq!(t_left.get_byte("pairlead"), Some(0));

        let t_right = by_pos(5, 4);
        assert_eq!(t_right.get_int("pairx"), Some(4));
        assert_eq!(t_right.get_int("pairz"), Some(4));
        assert_eq!(t_right.get_byte("pairlead"), Some(1));

        // Verify furnace + banner/bed state-derived NBT helpers too.
        let mut furnace = Compound::new();
        furnace.put_str("id", "minecraft:furnace");
        furnace.insert("lit_time_remaining", Tag::Short(120));
        furnace.insert("cooking_time_spent", Tag::Short(45));
        furnace.insert("lit_total_time", Tag::Short(200));
        let fb = convert_java_block_entity_to_bedrock(BlockPos::new(0, 64, 0), &furnace).unwrap();
        assert_eq!(fb.get_str("id"), Some("Furnace"));
        assert_eq!(fb.get_short("BurnTime"), Some(120));
        assert_eq!(fb.get_short("CookTime"), Some(45));
        assert_eq!(fb.get_short("BurnDuration"), Some(200));

        let red_banner_st = Block::from_name("minecraft:red_banner").unwrap().default_state();
        let mut banner = Compound::new();
        banner.put_str("id", "minecraft:banner");
        let bb = convert_java_block_entity_to_bedrock_with_state(
            BlockPos::new(0, 64, 0),
            Some(red_banner_st),
            &banner,
        )
        .unwrap();
        assert_eq!(bb.get_str("id"), Some("Banner"));
        assert_eq!(bb.get_int("Base"), Some(1)); // 15 - 14 (red)
    }
}
