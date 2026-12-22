//! (`ClientboundLevelChunkWithLightPacket`
//! + `ClientboundLevelChunkPacketData` + `ClientboundLightUpdatePacketData`).
//!
//! Layout after the packet id: `LevelChunkWithLight::encode` (mc-protocol)
//! writes `i32 x`, `i32 z` (big-endian) FIRST, then appends this body:
//! - `VarInt` heightmap count, per entry `VarInt` type id +
//!   `VarInt` long count + `i64` longs BE (only `sendToClient` types);
//!   `VarInt` section-buffer length + section bytes (each
//!   `Section::write_network`); `VarInt` block-entity count, per entry `u8`
//!   packed xz, `i16` y, `VarInt` block-entity-type registry id, NBT tag
//!   (EndTag for none)
//! - light data: four bitsets (VarInt byte count + little-endian bytes
//!   with trailing zero bytes trimmed)
//!   — sky mask, block mask, empty sky mask, empty block mask — then `VarInt`
//!   count + `VarInt` len + 2048 bytes for each sky layer, same for block.
//!
//! Everything is written straight into the caller's `Vec` — no per-section
//! temporary buffers.

use std::sync::Arc;

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::{Compound, Tag};
use mc_protocol::Encode;

use crate::block_entity_update;
use crate::chunk::{BlockEntities, Chunk};
use crate::codec::{write_long_array, write_varint};
use crate::heightmap::{Heightmap, Heightmaps, HEIGHTMAP_KINDS};
use crate::light::{LightData, SectionLight, LAYER_BYTES};
use crate::section::Section;

/// The chunk fields the body encoder reads ([`encode_packet_body`]): borrowed from a live chunk
/// ([`Chunk::packet_parts`]) or from a [`PacketSnapshot`] when the encode runs on another thread.
#[derive(Clone, Copy)]
pub struct PacketParts<'a> {
    pub heightmaps: &'a [Heightmap; 4],
    pub sections: &'a [Option<Arc<Section>>],
    pub block_entities: &'a [(BlockPos, Compound)],
    pub light: &'a [SectionLight],
    /// The chunk's `min_y` (`LevelHeightAccessor.getMinY`): maps a block entity's Y to its section.
    pub min_y: i32,
}

/// Conservative buffer estimate — exact section size + exact light layer
/// bytes + slack for heightmaps/block entities.
pub fn estimated_body_size(parts: PacketParts<'_>) -> usize {
    let mut n = 8 + 1024 + parts.block_entities.len() * 64;
    let empty_sz = empty_section_size();
    for s in parts.sections {
        n += s
            .as_ref()
            .map(|s| s.serialized_size())
            .unwrap_or(empty_sz);
    }
    let mut light_layers = 0usize;
    for l in parts.light {
        if matches!(l.sky, LightData::Data(_) | LightData::DataZero | LightData::Filled(_)) {
            light_layers += 1;
        }
        if matches!(l.block, LightData::Data(_) | LightData::DataZero | LightData::Filled(_)) {
            light_layers += 1;
        }
    }
    n += 64 + light_layers * (2 + LAYER_BYTES);
    n
}

/// Encode everything after `i32 x, i32 z` of
/// `ClientboundLevelChunkWithLightPacket` — i.e.
/// `ClientboundLevelChunkPacketData` + `ClientboundLightUpdatePacketData`.
/// The caller (`LevelChunkWithLight::encode`, mc-protocol) writes x/z itself;
/// the first version of this encoder wrote them again, shifting every field
/// 8 bytes right (the duplicated `z` parsed as heightmap-count 0, so the
/// client consumed nothing and desynced).
pub fn encode_chunk_packet_body(chunk: &Chunk, out: &mut Vec<u8>) {
    encode_packet_body(chunk.packet_parts(), out);
}

/// Optional custom section wire encoder hook (e.g. zero-copy inline Anti-Xray obfuscation).
/// Receives `(all_sections, section_index, out)` and writes the wire bytes for `all_sections[section_index]`.
pub type SectionWireEncoder = dyn Fn(&[Option<Arc<Section>>], usize, &mut Vec<u8>) + Send + Sync;

/// [`encode_chunk_packet_body`] over borrowed or snapshot parts.
pub fn encode_packet_body(parts: PacketParts<'_>, out: &mut Vec<u8>) {
    encode_packet_body_with_encoder(parts, None, out);
}

/// [`encode_packet_body`] with an optional per-section wire encoder override (zero overhead when `None`).
pub fn encode_packet_body_with_encoder(
    parts: PacketParts<'_>,
    encoder: Option<&SectionWireEncoder>,
    out: &mut Vec<u8>,
) {
    // ---- ClientboundLevelChunkPacketData.write ----
    // Heightmaps: only sendToClient types, in our storage order (the Java
    // map's wire order is unspecified anyway).
    let mut hm_count = 0i32;
    for (k, _) in HEIGHTMAP_KINDS.iter().zip(parts.heightmaps.iter()) {
        if k.send_to_client() {
            hm_count += 1;
        }
    }
    write_varint(out, hm_count);
    for (k, m) in HEIGHTMAP_KINDS.iter().zip(parts.heightmaps.iter()) {
        if k.send_to_client() {
            write_varint(out, k.wire_id());
            write_long_array(out, m.raw());
        }
    }

    // Section buffer: exact-size length prefix, then sections written
    // directly into `out` (absent sections serialize as all-air).
    let empty_sz = empty_section_size();
    if let Some(enc) = encoder {
        thread_local! {
            static SEC_BUF: std::cell::RefCell<Vec<u8>> = std::cell::RefCell::new(Vec::with_capacity(32 * 1024));
        }
        SEC_BUF.with(|cell| {
            let mut sec_buf = cell.borrow_mut();
            sec_buf.clear();
            let mut est = 0usize;
            for s in parts.sections {
                est += match s {
                    Some(s) => s.serialized_size(),
                    None => empty_sz,
                };
            }
            if sec_buf.capacity() < est {
                let needed = est.saturating_sub(sec_buf.len());
                sec_buf.reserve(needed);
            }
            for (idx, s) in parts.sections.iter().enumerate() {
                match s {
                    Some(_) => enc(parts.sections, idx, &mut sec_buf),
                    None => write_empty_section(&mut sec_buf),
                }
            }
            write_varint(out, sec_buf.len() as i32);
            out.reserve(sec_buf.len() + 64 + parts.block_entities.len() * 64);
            out.extend_from_slice(&sec_buf);
            if sec_buf.capacity() > 256 * 1024 {
                *sec_buf = Vec::with_capacity(32 * 1024);
            }
        });
    } else {
        let mut section_len = 0usize;
        for s in parts.sections {
            section_len += match s {
                Some(s) => s.serialized_size(),
                None => empty_sz,
            };
        }
        write_varint(out, section_len as i32);
        out.reserve(section_len + 64 + parts.block_entities.len() * 64);
        for s in parts.sections {
            match s {
                Some(s) => s.write_network(out),
                None => write_empty_section(out),
            }
        }
    }

    // Block entities (BlockEntityInfo.write): `u8` packedXZ =
    // (x&15)<<4 | z&15; `i16` y; VarInt block-entity-type id; NBT update
    // tag (`block_entity_update::update_tag`: the keys the type's `getUpdateTag` writes, or a lone
    // EndTag byte when empty — FriendlyByteBuf.writeNbt(null)).
    // Only materialized block entities are sent: vanilla iterates
    // `LevelChunk.getBlockEntities()` (ClientboundLevelChunkPacketData),
    // and an entry enters that map only once `BlockEntity.loadStatic` resolved its
    // type (BlockEntity). An entry whose type does not resolve is
    // skipped; writing type id 0 would show the client a furnace at its position.
    if parts.block_entities.is_empty() {
        write_varint(out, 0);
    } else {
        // Resolve each block entity's type string + registry id once (most chunks have 0..16).
        let mut resolved: Vec<(usize, i32, &str)> = Vec::with_capacity(parts.block_entities.len());
        for (idx, (pos, tag)) in parts.block_entities.iter().enumerate() {
            let ty = tag.get_str("id").unwrap_or("");
            if let Some(type_id) = mc_data::registry::protocol_id("minecraft:block_entity_type", ty) {
                resolved.push((idx, type_id, ty));
            } else {
                tracing::warn!(
                    "block entity at {},{},{} has unknown type '{}'; not sent",
                    pos.x,
                    pos.y,
                    pos.z,
                    ty
                );
            }
        }
        write_varint(out, resolved.len() as i32);
        for (idx, type_id, ty) in resolved {
            let (pos, tag) = &parts.block_entities[idx];
            out.push((((pos.x & 15) << 4) | (pos.z & 15)) as u8);
            out.extend_from_slice(&(pos.y as i16).to_be_bytes());
            write_varint(out, type_id);
            // `ClientboundLevelChunkPacketData.BlockEntityInfo.create` writes `getUpdateTag`, which holds only the
            // keys the type's override writes (`block_entity_update`): containers and furnaces send nothing.
            let trial_active = ty == "minecraft:trial_spawner" && trial_spawner_active(parts, *pos);
            let update = block_entity_update::update_tag(ty, trial_active, tag);
            if update.is_empty() {
                mc_nbt::write_network(&Tag::End, out).expect("write to Vec");
            } else {
                mc_nbt::write_network(&Tag::Compound(update), out).expect("write to Vec");
            }
        }
    }

    write_light_data(out, parts.light, u64::MAX, u64::MAX, None);
}

/// Encode a standalone light update directly from borrowed chunk rows. In
/// dimensions without a sky the caller passes a zero sky filter, even if a
/// legacy chunk happens to contain stored sky data.
pub fn encode_light_update(
    out: &mut Vec<u8>,
    pos: ChunkPos,
    light: &[SectionLight],
    sky_filter: u64,
    block_filter: u64,
) {
    write_light_data(out, light, sky_filter, block_filter, Some(pos));
}

/// Full chunks already have their coordinates in the enclosing packet.
/// Both forms share the mask encoding and ascending data-layer order.
#[inline]
fn write_light_data(
    out: &mut Vec<u8>,
    light: &[SectionLight],
    sky_filter: u64,
    block_filter: u64,
    coords: Option<ChunkPos>,
) {
    let (mut sky_mask, mut block_mask, mut empty_sky, mut empty_block) = (0u64, 0u64, 0u64, 0u64);
    for (i, section) in light.iter().enumerate() {
        if sky_filter & (1 << i) != 0 {
            match &section.sky {
                LightData::Absent => {}
                LightData::Empty => empty_sky |= 1 << i,
                _ => sky_mask |= 1 << i,
            }
        }
        if block_filter & (1 << i) != 0 {
            match &section.block {
                LightData::Absent => {}
                LightData::Empty => empty_block |= 1 << i,
                _ => block_mask |= 1 << i,
            }
        }
    }
    let sky_count = sky_mask.count_ones() as usize;
    let block_count = block_mask.count_ones() as usize;
    // Four single-word bitsets, optional coordinates and both layer counts
    // fit in 64 bytes. Every present layer has a two-byte length prefix.
    out.reserve(64 + (sky_count + block_count) * (LAYER_BYTES + 2));
    if let Some(pos) = coords {
        write_varint(out, pos.x);
        write_varint(out, pos.z);
    }
    write_mask(out, sky_mask);
    write_mask(out, block_mask);
    write_mask(out, empty_sky);
    write_mask(out, empty_block);
    for (mut mask, count, sky) in [(sky_mask, sky_count, true), (block_mask, block_count, false)] {
        write_varint(out, count as i32);
        while mask != 0 {
            let section = &light[mask.trailing_zeros() as usize];
            mask &= mask - 1;
            write_varint(out, LAYER_BYTES as i32);
            let layer = if sky { &section.sky } else { &section.block };
            layer.write_bytes(out);
        }
    }
}

/// `TrialSpawnerBlockEntity.getUpdateTag` reads the block state's `trial_spawner_state` (`TrialSpawnerBlockEntity`):
/// true when the spawner at `pos` is ACTIVE. The block state comes from the same sections the body encodes.
fn trial_spawner_active(parts: PacketParts<'_>, pos: BlockPos) -> bool {
    let rel = pos.y - parts.min_y;
    if rel < 0 {
        return false;
    }
    let Some(Some(section)) = parts.sections.get((rel >> 4) as usize) else {
        return false;
    };
    section
        .get_block((pos.x & 15) as usize, (pos.y & 15) as usize, (pos.z & 15) as usize)
        .property("trial_spawner_state")
        == Some("active")
}

/// 26.3 `ClientboundLightUpdatePacketData` writes each of the four masks
/// through `ByteBufCodecs.BIT_SET` (`ClientboundLightUpdatePacketData`),
/// i.e. `FriendlyByteBuf.writeByteArray(value.toByteArray())`
/// (`ByteBufCodecs`): a `VarInt` **byte** count followed by the
/// little-endian bytes with trailing zeros dropped. 26.2 used
/// `writeBitSet` → `writeLongArray` (a long count + big-endian words); keeping
/// that shape is what made every chunk packet oversized by the client's
/// reading of the section buffer.
fn write_mask(out: &mut Vec<u8>, mask: u64) {
    let le = mask.to_le_bytes();
    let mut len = le.len();
    while len > 0 && le[len - 1] == 0 {
        len -= 1;
    }
    write_varint(out, len as i32);
    out.extend_from_slice(&le[..len]);
}

/// A fully-air, all-plains section on the wire: `i16` 0, `i16` 0,
/// 0-bit block container (`u8` 0 + VarInt air id + no packed data),
/// 0-bit biome container (`u8` 0 + VarInt plains id + no packed data).
#[inline]
fn empty_section_size() -> usize {
    4 + 1 + crate::codec::varint_len(BlockState::AIR.0 as i32) + 1 + crate::codec::varint_len(crate::biome_plains() as i32)
}

fn write_empty_section(out: &mut Vec<u8>) {
    out.extend_from_slice(&[0; 4]);
    out.push(0); // block container: 0 bits
    write_varint(out, BlockState::AIR.0 as i32);
    out.push(0); // biome container: 0 bits
    write_varint(out, crate::biome_plains() as i32);
}

/// Owned copy of the fields [`encode_packet_body`] reads. A chunk frame job
/// carries one instead of a deep `Chunk` clone, and the body is encoded on the
/// IO worker that frames it.
#[derive(Clone)]
pub struct PacketSnapshot {
    heightmaps: Heightmaps,
    sections: Vec<Option<Arc<Section>>>,
    block_entities: BlockEntities,
    light: Box<[SectionLight]>,
    min_y: i32,
}

impl PacketSnapshot {
    /// Copy the body encoder's fields of `chunk` as they are now.
    /// `sections`, `block_entities`, and `light` data arrays are CoW `Arc`-cloned in O(1).
    pub fn of(chunk: &Chunk) -> Self {
        Self {
            heightmaps: chunk.heightmaps.clone(),
            sections: chunk.sections.clone(),
            block_entities: chunk.block_entities.clone(),
            light: chunk.light.clone(),
            min_y: chunk.range.min_y,
        }
    }

    pub fn parts(&self) -> PacketParts<'_> {
        PacketParts {
            heightmaps: &self.heightmaps,
            sections: &self.sections,
            block_entities: &self.block_entities,
            light: &self.light,
            min_y: self.min_y,
        }
    }
}

/// Per-thread framing state. The payload buffer and zlib context are reused
/// across frames; `FrameCompressor::encode_to_bytes` frames directly into an
/// exact-sized `Bytes` without an intermediate output `Vec` copy.
struct FrameEncoder {
    payload: Vec<u8>,
    zlib: mc_protocol::codec::FrameCompressor,
}

thread_local! {
    static FRAME_ENCODER: std::cell::RefCell<FrameEncoder> = std::cell::RefCell::new(FrameEncoder {
        payload: Vec::new(),
        zlib: mc_protocol::codec::FrameCompressor::new(),
    });
}

/// The finished `ClientboundLevelChunkWithLightPacket` frame of `pos` at
/// `threshold`: `VarInt len | [VarInt dataLen |] VarInt id | i32 x | i32 z | body`,
/// with the body encoded straight into the reused payload buffer.
pub fn frame_chunk_packet(pos: ChunkPos, parts: PacketParts<'_>, threshold: Option<usize>) -> bytes::Bytes {
    frame_chunk_packet_with_encoder(pos, parts, threshold, None)
}

/// [`frame_chunk_packet`] with an optional per-section wire encoder override (e.g. inline Anti-Xray).
pub fn frame_chunk_packet_with_encoder(
    pos: ChunkPos,
    parts: PacketParts<'_>,
    threshold: Option<usize>,
    encoder: Option<&SectionWireEncoder>,
) -> bytes::Bytes {
    FRAME_ENCODER.with(|cell| {
        let mut enc = cell.borrow_mut();
        let enc = &mut *enc;
        let payload = &mut enc.payload;
        payload.clear();
        mc_protocol::VarInt(mc_data::packets::play::clientbound::LEVEL_CHUNK_WITH_LIGHT).encode(payload);
        pos.x.encode(payload);
        pos.z.encode(payload);
        encode_packet_body_with_encoder(parts, encoder, payload);
        let frame = enc.zlib.encode_to_bytes(payload, threshold);
        if payload.capacity() > 256 * 1024 {
            *payload = Vec::with_capacity(64 * 1024);
        }
        frame
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::math::{BlockPos, ChunkPos};

    /// Regression: an overworld chunk's client packet body must remain
    /// byte-identical to the reference encoder.
    /// The deterministic chunk (stone y 0..40, grass at y=40, primed
    /// heightmaps) hashes to this SHA-256 over the encoded body.
    /// Repinned for 26.3: the light masks are `ByteBufCodecs.BIT_SET`
    /// (`ClientboundLightUpdatePacketData`) and the block-state ids
    /// follow the 26.3 `blocks.json`; the 26.3 decode tap reads this encoder's
    /// chunks with 0 errors.
    // Repinned for 26.4 block-state IDs.
    const OVERWORLD_BODY_SHA256: &str =
        "dd8c0b14866f747267c215bfafd72d00a6ef8dd87bfba4e3050ed9e715d70eba";

    #[test]
    fn overworld_packet_body_unchanged() {
        let mut chunk = crate::chunk::Chunk::new(
            ChunkPos { x: 3, z: -2 },
            crate::chunk::HeightRange::OVERWORLD,
        );
        let stone = BlockState::from_id(1).unwrap();
        let grass = mc_data::block::Block::from_name("minecraft:grass_block")
            .unwrap()
            .default_state();
        for y in 0..40 {
            for z in 0..16 {
                for x in 0..16 {
                    chunk.set_block(BlockPos { x: x as i32, y, z: z as i32 }, stone);
                }
            }
        }
        for z in 0..16 {
            for x in 0..16 {
                chunk.set_block(BlockPos { x: x as i32, y: 40, z: z as i32 }, grass);
            }
        }
        chunk.prime_heightmaps();
        chunk.invalidate_cache();
        let mut buf = Vec::new();
        encode_chunk_packet_body(&chunk, &mut buf);
        let hash = sha256_hex(&buf);
        assert_eq!(hash, OVERWORLD_BODY_SHA256, "overworld packet body changed");
    }

    /// Regression (staging beichen-meetups, bank48): stored block entities whose
    /// type does not resolve (no `id`, which the arena bank's chests carried, or
    /// an unknown one) are not written, so the body equals the body of the chunk
    /// without them. Vanilla only sends materialized block entities
    /// (`ClientboundLevelChunkPacketData`).
    #[test]
    fn unresolvable_block_entities_are_not_sent() {
        let chest = |x: i32, y: i32, z: i32| {
            let mut tag = Compound::new();
            tag.insert("id", Tag::String("minecraft:chest".to_string()));
            tag.insert("x", Tag::Int(x));
            tag.insert("y", Tag::Int(y));
            tag.insert("z", Tag::Int(z));
            tag
        };
        let mut untyped = Compound::new();
        untyped.insert("LootTable", Tag::String("minecraft:chests/simple_dungeon".to_string()));
        let mut unknown = chest(3, 64, 4);
        unknown.insert("id", Tag::String("minecraft:not_a_block_entity".to_string()));
        let valid = (BlockPos { x: 1, y: 64, z: 2 }, chest(1, 64, 2));

        let stone = BlockState::from_id(1).unwrap();
        let build = |entries: Vec<(BlockPos, Compound)>| {
            let mut chunk = Chunk::new(ChunkPos { x: 0, z: 0 }, crate::chunk::HeightRange::OVERWORLD);
            for y in 60..66 {
                chunk.set_block(BlockPos { x: 1, y, z: 2 }, stone);
            }
            chunk.block_entities = entries.into();
            chunk.invalidate_cache();
            let mut buf = Vec::new();
            encode_chunk_packet_body(&chunk, &mut buf);
            buf
        };
        let clean = build(vec![valid.clone()]);
        let dirty = build(vec![
            valid,
            (BlockPos { x: 0, y: 0, z: 0 }, untyped),
            (BlockPos { x: 3, y: 64, z: 4 }, unknown),
        ]);
        assert_eq!(dirty, clean);
    }

    /// Furnace-family and brewing-stand block entities send no update tag, as vanilla does: their stored compound
    /// (items, cook timers, brew time) is server state, so the body equals the body of the bare entry.
    #[test]
    fn furnace_and_brewing_stand_send_no_update_tag() {
        let stone = BlockState::from_id(1).unwrap();
        let entry = |id: &str, stored: bool| {
            let mut tag = Compound::new();
            tag.insert("id", Tag::String(id.to_string()));
            tag.insert("x", Tag::Int(1));
            tag.insert("y", Tag::Int(64));
            tag.insert("z", Tag::Int(2));
            if stored {
                tag.insert("cooking_time_spent", Tag::Int(37));
                tag.insert("lit_time_remaining", Tag::Int(1200));
                tag.insert("BrewTime", Tag::Int(400));
            }
            tag
        };
        let build = |id: &str, stored: bool| {
            let mut chunk = Chunk::new(ChunkPos { x: 0, z: 0 }, crate::chunk::HeightRange::OVERWORLD);
            for y in 60..66 {
                chunk.set_block(BlockPos { x: 1, y, z: 2 }, stone);
            }
            chunk.block_entities = vec![(BlockPos { x: 1, y: 64, z: 2 }, entry(id, stored))].into();
            chunk.invalidate_cache();
            let mut buf = Vec::new();
            encode_chunk_packet_body(&chunk, &mut buf);
            buf
        };
        for id in ["minecraft:furnace", "minecraft:blast_furnace", "minecraft:smoker", "minecraft:brewing_stand"] {
            assert_eq!(build(id, true), build(id, false), "{id}: the stored compound is not sent");
        }
    }

    /// Block-entity bodies carry only the vanilla update-tag subset (`block_entity_update`): a container's items
    /// never reach the body, a sign drops keys its `saveCustomOnly` does not write, a vault drops all but
    /// `shared_data` (`VaultBlockEntity`), and a trial spawner sends its next spawn time only while ACTIVE
    /// (`TrialSpawnerStateData`). Each pair is compared with the body of the bare entry.
    #[test]
    fn block_entity_bodies_carry_only_the_vanilla_update_tag() {
        let stone = BlockState::from_id(1).unwrap();
        let default_of = |name: &str| mc_data::block::Block::from_name(name).unwrap().default_state();
        let body = |state: BlockState, id: &str, stored: Compound| {
            let mut chunk = Chunk::new(ChunkPos { x: 0, z: 0 }, crate::chunk::HeightRange::OVERWORLD);
            for y in 60..66 {
                chunk.set_block(BlockPos { x: 1, y, z: 2 }, stone);
            }
            chunk.set_block(BlockPos { x: 1, y: 64, z: 2 }, state);
            let mut tag = Compound::new();
            tag.put_str("id", id);
            tag.put_int("x", 1);
            tag.put_int("y", 64);
            tag.put_int("z", 2);
            for (k, v) in stored.iter() {
                tag.insert(k, v.clone());
            }
            chunk.block_entities = vec![(BlockPos { x: 1, y: 64, z: 2 }, tag)].into();
            chunk.invalidate_cache();
            let mut buf = Vec::new();
            encode_chunk_packet_body(&chunk, &mut buf);
            buf
        };
        let contains = |hay: &[u8], needle: &str| hay.windows(needle.len()).any(|w| w == needle.as_bytes());

        let mut slot = Compound::new();
        slot.insert("Slot", Tag::Byte(0));
        slot.put_str("id", "minecraft:diamond");
        slot.insert("count", Tag::Int(64));
        let mut loaded = Compound::new();
        loaded.insert("Items", Tag::List(mc_nbt::List(vec![Tag::Compound(slot)])));
        for id in ["minecraft:chest", "minecraft:barrel", "minecraft:hopper", "minecraft:shulker_box"] {
            let ty = default_of(id);
            assert_eq!(body(ty, id, loaded.clone()), body(ty, id, Compound::new()), "{id}: items are not sent");
        }

        let sign = default_of("minecraft:oak_sign");
        let mut clean = Compound::new();
        clean.put_str("front_text", "");
        clean.insert("is_waxed", Tag::Byte(0));
        let mut junk = clean.clone();
        junk.insert("components", Tag::Compound(Compound::new()));
        junk.insert("keepPacked", Tag::Byte(0));
        assert_eq!(body(sign, "minecraft:sign", junk), body(sign, "minecraft:sign", clean.clone()));

        let vault = default_of("minecraft:vault");
        let mut vault_full = clean.clone();
        vault_full.insert("config", Tag::Compound(Compound::new()));
        vault_full.insert("server_data", Tag::Compound(Compound::new()));
        vault_full.insert("shared_data", Tag::Compound(Compound::new()));
        let vault_bare = body(vault, "minecraft:vault", vault_full.clone());
        assert!(contains(&vault_bare, "shared_data"));
        assert!(!contains(&vault_bare, "server_data") && !contains(&vault_bare, "config"));
        let mut shared_only = Compound::new();
        shared_only.insert("shared_data", Tag::Compound(Compound::new()));
        assert_eq!(vault_bare, body(vault, "minecraft:vault", shared_only));

        let spawner_default = default_of("minecraft:trial_spawner");
        let active = spawner_default.with_property("trial_spawner_state", "active").expect("state");
        let inactive = spawner_default.with_property("trial_spawner_state", "inactive").expect("state");
        let mut next = Compound::new();
        next.insert("next_mob_spawns_at", Tag::Long(900));
        let on = body(active, "minecraft:trial_spawner", next.clone());
        let off = body(inactive, "minecraft:trial_spawner", next);
        assert!(contains(&on, "next_mob_spawns_at"));
        assert!(!contains(&off, "next_mob_spawns_at"));
    }

    /// SHA-256 (FIPS 180-4) — the crate has no hashing dep.
    fn sha256_hex(data: &[u8]) -> String {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
            0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
            0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
            0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
            0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
            0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
            0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
        ];
        let mut h: [u32; 8] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
            0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
        ];
        let mut msg = data.to_vec();
        let bit_len = (data.len() as u64) * 8;
        msg.push(0x80);
        while msg.len() % 64 != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&bit_len.to_be_bytes());
        for block in msg.chunks(64) {
            let mut w = [0u32; 64];
            for (i, word) in block.chunks(4).enumerate() {
                w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
            }
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
                w[i] = w[i - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[i - 7])
                    .wrapping_add(s1);
            }
            let mut a = h[0];
            let mut b = h[1];
            let mut c = h[2];
            let mut d = h[3];
            let mut e = h[4];
            let mut f = h[5];
            let mut g = h[6];
            let mut hh = h[7];
            for i in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ ((!e) & g);
                let t1 = hh
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add(K[i])
                    .wrapping_add(w[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let mj = (a & b) ^ (a & c) ^ (b & c);
                let t2 = s0.wrapping_add(mj);
                hh = g;
                g = f;
                f = e;
                e = d.wrapping_add(t1);
                d = c;
                c = b;
                b = a;
                a = t1.wrapping_add(t2);
            }
            h[0] = h[0].wrapping_add(a);
            h[1] = h[1].wrapping_add(b);
            h[2] = h[2].wrapping_add(c);
            h[3] = h[3].wrapping_add(d);
            h[4] = h[4].wrapping_add(e);
            h[5] = h[5].wrapping_add(f);
            h[6] = h[6].wrapping_add(g);
            h[7] = h[7].wrapping_add(hh);
        }
        h.iter().map(|v| format!("{v:08x}")).collect()
    }

    /// `frame_chunk_packet` (a reused encoder) frames exactly what the old path built: the body, prefixed by
    /// `VarInt id | i32 x | i32 z`, deflated through a fresh zlib context. A snapshot taken before an edit keeps
    /// encoding the chunk as it was. (Not run in this slice: the orchestrator runs it on the final SHA.)
    #[test]
    fn frame_chunk_packet_matches_body_then_fresh_frame() {
        use mc_protocol::Encode;
        let pos = ChunkPos { x: 3, z: -2 };
        let mut chunk = crate::chunk::Chunk::new(pos, crate::chunk::HeightRange::OVERWORLD);
        let stone = BlockState::from_id(1).unwrap();
        for y in 0..40 {
            for x in 0..16 {
                chunk.set_block(BlockPos::new(x, y, 5), stone);
            }
        }
        let mut body = Vec::new();
        encode_chunk_packet_body(&chunk, &mut body);
        let snapshot = PacketSnapshot::of(&chunk);
        chunk.set_block(BlockPos::new(1, 60, 1), stone);

        let mut payload = Vec::new();
        mc_protocol::VarInt(mc_data::packets::play::clientbound::LEVEL_CHUNK_WITH_LIGHT).encode(&mut payload);
        pos.x.encode(&mut payload);
        pos.z.encode(&mut payload);
        payload.extend_from_slice(&body);
        for threshold in [None, Some(0), Some(256), Some(1 << 20)] {
            let mut fresh = Vec::new();
            mc_protocol::codec::encode_frame_body_raw(&payload, threshold, &mut fresh);
            // Twice: the second frame reuses the thread's encoder state.
            for _ in 0..2 {
                let framed = frame_chunk_packet(pos, snapshot.parts(), threshold);
                assert_eq!(&framed[..], &fresh[..], "chunk threshold {threshold:?}");
            }
        }
        let mut edited_body = Vec::new();
        encode_packet_body(snapshot.parts(), &mut edited_body);
        assert_eq!(edited_body, body, "the snapshot is the chunk before the edit");
    }

    #[test]
    fn encode_packet_body_light_variants_and_block_entities_parity() {
        let pos = ChunkPos { x: -4, z: 7 };
        let mut chunk = crate::chunk::Chunk::new(pos, crate::chunk::HeightRange::OVERWORLD);
        let stone = BlockState::from_id(1).unwrap();
        for y in 60..66 {
            chunk.set_block(BlockPos::new(pos.x * 16 + 2, y, pos.z * 16 + 3), stone);
        }
        if chunk.light.len() >= 6 {
            chunk.light[0].sky = LightData::Absent;
            chunk.light[1].sky = LightData::Empty;
            chunk.light[2].sky = LightData::Filled(15);
            chunk.light[3].sky = LightData::from_bytes(Box::new([0x5a; LAYER_BYTES]));
            chunk.light[1].block = LightData::Filled(9);
            chunk.light[4].block = LightData::from_bytes(Box::new([0x3c; LAYER_BYTES]));
        }
        let mut sign = Compound::new();
        sign.put_str("id", "minecraft:sign");
        sign.put_str("front_text", "hello");
        let mut chest = Compound::new();
        chest.put_str("id", "minecraft:chest");
        let mut unknown = Compound::new();
        unknown.put_str("id", "minecraft:unknown_be");
        chunk.block_entities = vec![
            (BlockPos::new(pos.x * 16 + 2, 64, pos.z * 16 + 3), sign),
            (BlockPos::new(pos.x * 16 + 3, 64, pos.z * 16 + 3), unknown),
            (BlockPos::new(pos.x * 16 + 4, 64, pos.z * 16 + 3), chest),
        ]
        .into();
        chunk.prime_heightmaps();

        let mut body = Vec::with_capacity(estimated_body_size(chunk.packet_parts()));
        encode_chunk_packet_body(&chunk, &mut body);
        let snapshot = PacketSnapshot::of(&chunk);
        let mut snap_body = Vec::new();
        encode_packet_body(snapshot.parts(), &mut snap_body);
        assert_eq!(snap_body, body);
        let direct = frame_chunk_packet(pos, chunk.packet_parts(), Some(256));
        let snap = frame_chunk_packet(pos, snapshot.parts(), Some(256));
        assert_eq!(&snap[..], &direct[..]);
    }
}
