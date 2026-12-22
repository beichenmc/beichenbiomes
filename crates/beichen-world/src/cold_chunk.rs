//! Lossless LZ4-compressed cold-chunk tier (`ColdChunk`) for non-ticking
//! halo/view-only chunks (M8).
//!
//! A resident Overworld [`Chunk`] with full sections, light layers, and
//! heightmaps occupies ~45–60 KiB uncompressed. Freezing non-ticking chunks
//! (`!lc.is_ticking()`) into an LZ4 frame shrinks them to ~6–12 KiB while
//! preserving 100% bit-exact parity (sections, biomes, light layers including
//! `DataZero`, heightmaps, `SkyLightSources`, block entities, pending ticks,
//! blending, post-processing, and `extra` NBT) and rehydrating in ~150 µs on
//! demand.

use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::Compound;
use mc_world::chunk::{BlendingPacked, Chunk, ChunkStatusName, HeightRange, SavedTick};
use mc_world::heightmap::{Heightmap, Heightmaps};
use mc_world::light::{LAYER_BYTES, LightData, SectionLight, SkyLightSources};
use mc_world::section::Section;
use rustc_hash::FxHashMap;

use crate::state::{ChunkStatus, LoadedChunk};

const MAGIC: [u8; 4] = *b"BCC2";

/// One lossless LZ4-compressed cold chunk.
#[derive(Clone)]
pub struct ColdChunk {
    pub pos: ChunkPos,
    pub range: HeightRange,
    pub status: ChunkStatus,
    pub in_halo: bool,
    pub unviewed_ticks: u32,
    pub dirty: bool,
    /// `Chunk::cache_generation()` at freeze time so `World::framed_probe` can
    /// serve cache hits from `framed_cache` without thawing the cold chunk.
    pub cache_generation: u64,
    payload: Box<[u8]>,
}

impl ColdChunk {
    /// Compress a [`LoadedChunk`] into a lossless [`ColdChunk`].
    pub fn freeze(lc: &LoadedChunk) -> Result<Self, String> {
        let mut raw = Vec::with_capacity(8192);
        encode_chunk_raw(&lc.chunk, &mut raw)?;
        let compressed = lz4_flex::compress_prepend_size(&raw).into_boxed_slice();
        Ok(Self {
            pos: lc.chunk.pos,
            range: lc.chunk.range,
            status: lc.status,
            in_halo: lc.in_halo,
            unviewed_ticks: lc.unviewed_ticks,
            dirty: lc.chunk.is_dirty(),
            cache_generation: lc.chunk.cache_generation(),
            payload: compressed,
        })
    }

    /// Safe read-only fallback for `&World::block_state` when an un-thawed cold
    /// chunk is probed from a read-only reference.
    pub fn read_block(&self, pos: BlockPos) -> mc_data::block::BlockState {
        self.thaw()
            .map(|lc| lc.chunk.get_block(pos))
            .unwrap_or(mc_data::block::BlockState::AIR)
    }

    /// Transparently rehydrate this [`ColdChunk`] back into a [`LoadedChunk`].
    pub fn thaw(&self) -> Result<LoadedChunk, String> {
        let raw = lz4_flex::decompress_size_prepended(&self.payload)
            .map_err(|e| format!("cold chunk LZ4 decompress failed: {e}"))?;
        let mut cursor = raw.as_slice();
        let mut chunk = decode_chunk_raw(self.pos, self.range, &mut cursor)?;
        chunk.set_dirty(self.dirty);
        if !cursor.is_empty() {
            return Err(format!(
                "cold chunk trailing bytes: {} unread",
                cursor.len()
            ));
        }
        Ok(LoadedChunk {
            chunk,
            unviewed_ticks: self.unviewed_ticks,
            status: self.status,
            in_halo: self.in_halo,
        })
    }

    /// Compressed payload size in bytes.
    #[inline]
    pub fn compressed_bytes(&self) -> usize {
        self.payload.len()
    }
}

/// Process-local store of LZ4-compressed cold chunks owned by [`crate::state::World`].
#[derive(Default)]
pub struct ColdChunkStore {
    chunks: FxHashMap<ChunkPos, ColdChunk>,
    total_bytes: usize,
}

impl ColdChunkStore {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.chunks.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    #[inline]
    pub fn contains(&self, pos: ChunkPos) -> bool {
        self.chunks.contains_key(&pos)
    }

    #[inline]
    pub fn compressed_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Freeze and store `lc`, replacing any previous entry at `lc.chunk.pos`.
    pub fn insert_frozen(&mut self, lc: &LoadedChunk) -> Result<usize, String> {
        let cold = ColdChunk::freeze(lc)?;
        let bytes = cold.compressed_bytes();
        if let Some(prev) = self.chunks.insert(cold.pos, cold) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.compressed_bytes());
        }
        self.total_bytes += bytes;
        Ok(bytes)
    }

    /// Remove and thaw the cold chunk at `pos`, if present.
    pub fn take_thawed(&mut self, pos: ChunkPos) -> Result<Option<LoadedChunk>, String> {
        let Some(cold) = self.chunks.remove(&pos) else {
            return Ok(None);
        };
        self.total_bytes = self.total_bytes.saturating_sub(cold.compressed_bytes());
        cold.thaw().map(Some)
    }

    /// Drop a cold chunk without thawing it (e.g. on chunk unload).
    pub fn remove(&mut self, pos: ChunkPos) -> Option<ColdChunk> {
        let cold = self.chunks.remove(&pos)?;
        self.total_bytes = self.total_bytes.saturating_sub(cold.compressed_bytes());
        Some(cold)
    }

    /// Iterate over all frozen chunk positions.
    pub fn positions(&self) -> impl Iterator<Item = ChunkPos> + '_ {
        self.chunks.keys().copied()
    }

    /// Borrow a frozen chunk entry.
    pub fn get(&self, pos: ChunkPos) -> Option<&ColdChunk> {
        self.chunks.get(&pos)
    }

    /// Mutably borrow a frozen chunk entry (e.g. to age `unviewed_ticks` without thawing).
    pub fn get_mut(&mut self, pos: ChunkPos) -> Option<&mut ColdChunk> {
        self.chunks.get_mut(&pos)
    }

    /// Iterate over all frozen chunks.
    pub fn iter(&self) -> impl Iterator<Item = (&ChunkPos, &ColdChunk)> {
        self.chunks.iter()
    }

    /// Mutably iterate over all frozen chunks.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&ChunkPos, &mut ColdChunk)> {
        self.chunks.iter_mut()
    }
}

fn encode_light_layer(layer: &LightData, out: &mut Vec<u8>) {
    match layer {
        LightData::Absent => out.push(0),
        LightData::Empty => out.push(1),
        LightData::Filled(v) => {
            out.push(2);
            out.push(*v);
        }
        LightData::DataZero => out.push(4),
        LightData::Data(arr) => {
            out.push(3);
            out.extend_from_slice(&arr[..]);
        }
    }
}

fn decode_light_layer(inp: &mut &[u8]) -> Result<LightData, String> {
    let tag = read_u8(inp)?;
    match tag {
        0 => Ok(LightData::Absent),
        1 => Ok(LightData::Empty),
        2 => Ok(LightData::Filled(read_u8(inp)?)),
        3 => {
            let bytes = take(inp, LAYER_BYTES)?;
            let mut arr = Box::new([0u8; LAYER_BYTES]);
            arr.copy_from_slice(bytes);
            Ok(LightData::Data(arr.into()))
        }
        4 => Ok(LightData::DataZero),
        other => Err(format!("unknown cold light layer tag {other}")),
    }
}

fn encode_compound(c: &Compound, out: &mut Vec<u8>) -> Result<(), String> {
    let mut buf = Vec::new();
    mc_nbt::write_named("", c, &mut buf).map_err(|e| format!("nbt encode: {e}"))?;
    out.extend_from_slice(&(buf.len() as u32).to_le_bytes());
    out.extend_from_slice(&buf);
    Ok(())
}

fn decode_compound(inp: &mut &[u8]) -> Result<Compound, String> {
    let len = read_u32(inp)? as usize;
    let bytes = take(inp, len)?;
    let (_name, c) = mc_nbt::read_named(bytes).map_err(|e| format!("nbt decode: {e}"))?;
    Ok(c)
}

fn encode_str(s: &str, out: &mut Vec<u8>) {
    let bytes = s.as_bytes();
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
}

fn decode_str(inp: &mut &[u8]) -> Result<String, String> {
    let len = read_u32(inp)? as usize;
    let bytes = take(inp, len)?;
    String::from_utf8(bytes.to_vec()).map_err(|e| format!("invalid utf8 in cold chunk: {e}"))
}

fn encode_ticks(ticks: &[SavedTick], out: &mut Vec<u8>) -> Result<(), String> {
    out.extend_from_slice(&(ticks.len() as u32).to_le_bytes());
    for t in ticks {
        encode_str(&t.name, out);
        out.extend_from_slice(&t.pos.x.to_le_bytes());
        out.extend_from_slice(&t.pos.y.to_le_bytes());
        out.extend_from_slice(&t.pos.z.to_le_bytes());
        out.extend_from_slice(&t.delay.to_le_bytes());
        out.extend_from_slice(&t.priority.to_le_bytes());
        out.push(t.extra.is_some() as u8);
        if let Some(extra) = &t.extra {
            encode_compound(extra, out)?;
        }
    }
    Ok(())
}

fn decode_ticks(inp: &mut &[u8]) -> Result<Vec<SavedTick>, String> {
    let count = read_u32(inp)? as usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let name = decode_str(inp)?;
        let x = read_i32(inp)?;
        let y = read_i32(inp)?;
        let z = read_i32(inp)?;
        let delay = read_i32(inp)?;
        let priority = read_i32(inp)?;
        let extra = match read_u8(inp)? {
            0 => None,
            1 => Some(std::sync::Arc::new(decode_compound(inp)?)),
            v => return Err(format!("bad saved tick extension marker {v}")),
        };
        out.push(SavedTick {
            extra,
            name,
            pos: BlockPos::new(x, y, z),
            delay,
            priority,
        });
    }
    Ok(out)
}

fn encode_chunk_raw(chunk: &Chunk, out: &mut Vec<u8>) -> Result<(), String> {
    out.extend_from_slice(&MAGIC);
    out.push(chunk.replaceable as u8);
    out.push(chunk.light_correct as u8);
    out.extend_from_slice(&chunk.last_update.to_le_bytes());
    out.extend_from_slice(&chunk.inhabited_time.to_le_bytes());
    encode_str(chunk.status.as_str(), out);

    // Sections.
    out.extend_from_slice(&(chunk.sections.len() as u16).to_le_bytes());
    for slot in &chunk.sections {
        match slot {
            None => out.push(0),
            Some(sec) => {
                out.push(1);
                sec.encode_snapshot(out);
            }
        }
    }

    // Heightmaps (4).
    for hm in chunk.heightmaps.iter() {
        let raw = hm.raw();
        out.extend_from_slice(&(raw.len() as u16).to_le_bytes());
        for &w in raw {
            out.extend_from_slice(&w.to_le_bytes());
        }
    }

    // Light layers.
    out.extend_from_slice(&(chunk.light.len() as u16).to_le_bytes());
    for sl in chunk.light.iter() {
        encode_light_layer(&sl.sky, out);
        encode_light_layer(&sl.block, out);
    }

    // SkyLightSources (lazy or populated).
    match chunk.sky_sources.raw_slice_opt() {
        None => out.push(0),
        Some(arr) => {
            out.push(1);
            for &y in arr {
                out.extend_from_slice(&y.to_le_bytes());
            }
        }
    }

    // Block entities.
    out.extend_from_slice(&(chunk.block_entities.len() as u32).to_le_bytes());
    for (pos, tag) in chunk.block_entities.as_slice() {
        out.extend_from_slice(&pos.x.to_le_bytes());
        out.extend_from_slice(&pos.y.to_le_bytes());
        out.extend_from_slice(&pos.z.to_le_bytes());
        encode_compound(tag, out)?;
    }

    // Extra NBT.
    if chunk.extra.is_empty() {
        out.push(0);
    } else {
        out.push(1);
        encode_compound(&chunk.extra, out)?;
    }

    // Pending block & fluid ticks.
    encode_ticks(&chunk.block_ticks, out)?;
    encode_ticks(&chunk.fluid_ticks, out)?;

    // Post-processing queues.
    if !chunk.has_post_processing() {
        out.extend_from_slice(&0u16.to_le_bytes());
    } else {
        let count = chunk.sections.len();
        out.extend_from_slice(&(count as u16).to_le_bytes());
        for i in 0..count {
            let list = chunk.post_processing_section(i);
            out.extend_from_slice(&(list.len() as u16).to_le_bytes());
            for &packed in list {
                out.extend_from_slice(&packed.to_le_bytes());
            }
        }
    }

    // Blending data.
    match &chunk.blending {
        None => out.push(0),
        Some(b) => {
            out.push(1);
            out.extend_from_slice(&b.min_section.to_le_bytes());
            out.extend_from_slice(&b.max_section.to_le_bytes());
            match &b.heights {
                None => out.push(0),
                Some(h) => {
                    out.push(1);
                    out.extend_from_slice(&(h.len() as u16).to_le_bytes());
                    for &f in h {
                        out.extend_from_slice(&f.to_le_bytes());
                    }
                }
            }
            encode_compound(&b.extra, out)?;
        }
    }

    // Preserved unknown section keys, keyed by section Y.
    match chunk.section_extras() {
        None => out.extend_from_slice(&0u32.to_le_bytes()),
        Some(extras) => {
            out.extend_from_slice(&(extras.len() as u32).to_le_bytes());
            for (sec_y, extra) in extras {
                out.extend_from_slice(&sec_y.to_le_bytes());
                encode_compound(extra, out)?;
            }
        }
    }

    // Stored light layers of light-only rows, keyed by section Y.
    match chunk.orphan_lights() {
        None => out.extend_from_slice(&0u32.to_le_bytes()),
        Some(rows) => {
            out.extend_from_slice(&(rows.len() as u32).to_le_bytes());
            for (sec_y, sl) in rows {
                out.extend_from_slice(&sec_y.to_le_bytes());
                encode_light_layer(&sl.sky, out);
                encode_light_layer(&sl.block, out);
            }
        }
    }

    Ok(())
}

fn decode_chunk_raw(
    pos: ChunkPos,
    range: HeightRange,
    inp: &mut &[u8],
) -> Result<Chunk, String> {
    let magic = take(inp, 4)?;
    if magic != MAGIC {
        return Err("invalid cold chunk magic".into());
    }
    let replaceable = read_u8(inp)? != 0;
    let light_correct = read_u8(inp)? != 0;
    let last_update = read_i64(inp)?;
    let inhabited_time = read_i64(inp)?;
    let status = ChunkStatusName::from_name(&decode_str(inp)?);

    let sec_len = read_u16(inp)? as usize;
    let mut sections = Vec::with_capacity(sec_len);
    for _ in 0..sec_len {
        match read_u8(inp)? {
            0 => sections.push(None),
            1 => {
                let sec = Section::decode_snapshot(inp)?;
                // M5: re-intern uniform sections on thaw for zero duplicate Arc<Section>.
                sections.push(Some(sec.into_shared_arc()));
            }
            other => return Err(format!("unknown cold section tag {other}")),
        }
    }

    let mut hm_vec = Vec::with_capacity(4);
    let mut hm_scratch = Vec::with_capacity(37);
    for _ in 0..4 {
        let raw_len = read_u16(inp)? as usize;
        let bytes = take(inp, raw_len * 8)?;
        hm_scratch.clear();
        for w in bytes.chunks_exact(8) {
            hm_scratch.push(u64::from_le_bytes(w.try_into().unwrap()));
        }
        hm_vec.push(Heightmap::from_raw_u64(range, &hm_scratch)?);
    }
    let heightmaps: Heightmaps = <[Heightmap; 4]>::try_from(hm_vec)
        .map_err(|_| "expected 4 heightmaps".to_string())?
        .into();

    let light_len = read_u16(inp)? as usize;
    let mut light = Vec::with_capacity(light_len);
    for _ in 0..light_len {
        let sky = decode_light_layer(inp)?;
        let block = decode_light_layer(inp)?;
        light.push(SectionLight { sky, block });
    }

    let sky_sources = match read_u8(inp)? {
        0 => SkyLightSources::new(range),
        1 => {
            let bytes = take(inp, 256 * 2)?;
            let mut arr = [0i16; 256];
            for (dst, c) in arr.iter_mut().zip(bytes.chunks_exact(2)) {
                *dst = i16::from_le_bytes([c[0], c[1]]);
            }
            SkyLightSources::from_raw_slice(range, arr)
        }
        other => return Err(format!("unknown sky_sources tag {other}")),
    };

    let be_count = read_u32(inp)? as usize;
    let mut bes = Vec::with_capacity(be_count);
    for _ in 0..be_count {
        let x = read_i32(inp)?;
        let y = read_i32(inp)?;
        let z = read_i32(inp)?;
        let tag = decode_compound(inp)?;
        bes.push((BlockPos::new(x, y, z), tag));
    }

    let extra = match read_u8(inp)? {
        0 => Compound::new(),
        1 => decode_compound(inp)?,
        other => return Err(format!("unknown extra tag {other}")),
    };

    let block_ticks = decode_ticks(inp)?;
    let fluid_ticks = decode_ticks(inp)?;

    let pp_len = read_u16(inp)? as usize;
    let mut pp: Vec<Vec<u16>> = Vec::with_capacity(pp_len);
    for _ in 0..pp_len {
        let n = read_u16(inp)? as usize;
        let bytes = take(inp, n * 2)?;
        let mut list = Vec::with_capacity(n);
        for c in bytes.chunks_exact(2) {
            list.push(u16::from_le_bytes([c[0], c[1]]));
        }
        pp.push(list);
    }

    let blending = match read_u8(inp)? {
        0 => None,
        1 => {
            let min_section = read_i32(inp)?;
            let max_section = read_i32(inp)?;
            let heights = match read_u8(inp)? {
                0 => None,
                1 => {
                    let n = read_u16(inp)? as usize;
                    let bytes = take(inp, n * 4)?;
                    let mut h = Vec::with_capacity(n);
                    for c in bytes.chunks_exact(4) {
                        h.push(f32::from_le_bytes(c.try_into().unwrap()));
                    }
                    Some(h)
                }
                other => return Err(format!("unknown blending heights tag {other}")),
            };
            let extra = decode_compound(inp)?;
            Some(BlendingPacked {
                min_section,
                max_section,
                heights,
                extra,
            })
        }
        other => return Err(format!("unknown blending tag {other}")),
    };

    let section_extras_count = read_u32(inp)? as usize;
    let mut section_extras: Vec<(i32, Compound)> = Vec::with_capacity(section_extras_count);
    for _ in 0..section_extras_count {
        let sec_y = read_i32(inp)?;
        section_extras.push((sec_y, decode_compound(inp)?));
    }

    // Trailing orphan-light rows; an exhausted payload (pre-field blob)
    // reads as none.
    let mut orphan_lights: Vec<(i32, SectionLight)> = Vec::new();
    if !inp.is_empty() {
        let count = read_u32(inp)? as usize;
        for _ in 0..count {
            let sec_y = read_i32(inp)?;
            let sky = decode_light_layer(inp)?;
            let block = decode_light_layer(inp)?;
            orphan_lights.push((sec_y, SectionLight { sky, block }));
        }
    }

    let mut chunk = Chunk::new(pos, range);
    chunk.replaceable = replaceable;
    chunk.light_correct = light_correct;
    chunk.last_update = last_update;
    chunk.inhabited_time = inhabited_time;
    chunk.status = status;
    chunk.sections = sections;
    chunk.sync_random_tick_mask();
    chunk.heightmaps = heightmaps;
    chunk.light = light.into_boxed_slice();
    chunk.sky_sources = sky_sources;
    chunk.block_entities = bes.into();
    chunk.extra = extra;
    chunk.block_ticks = block_ticks;
    chunk.fluid_ticks = fluid_ticks;
    for (sec_idx, list) in pp.into_iter().enumerate() {
        for packed in list {
            chunk.push_post_processing(sec_idx, packed);
        }
    }
    chunk.blending = blending;
    for (sec_y, extra) in section_extras {
        chunk.set_section_extra(sec_y, extra);
    }
    for (sec_y, sl) in orphan_lights {
        chunk.set_orphan_light(sec_y, sl);
    }
    chunk.invalidate_cache();
    Ok(chunk)
}

fn take<'a>(inp: &mut &'a [u8], n: usize) -> Result<&'a [u8], String> {
    if inp.len() < n {
        return Err("truncated cold chunk payload".into());
    }
    let (head, tail) = inp.split_at(n);
    *inp = tail;
    Ok(head)
}

fn read_u8(inp: &mut &[u8]) -> Result<u8, String> {
    Ok(take(inp, 1)?[0])
}

fn read_u16(inp: &mut &[u8]) -> Result<u16, String> {
    Ok(u16::from_le_bytes(take(inp, 2)?.try_into().unwrap()))
}

fn read_u32(inp: &mut &[u8]) -> Result<u32, String> {
    Ok(u32::from_le_bytes(take(inp, 4)?.try_into().unwrap()))
}

fn read_i32(inp: &mut &[u8]) -> Result<i32, String> {
    Ok(i32::from_le_bytes(take(inp, 4)?.try_into().unwrap()))
}

fn read_i64(inp: &mut &[u8]) -> Result<i64, String> {
    Ok(i64::from_le_bytes(take(inp, 8)?.try_into().unwrap()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::block::Block;
    use mc_world::packet::encode_chunk_packet_body;

    #[test]
    fn cold_chunk_round_trip_is_bit_exact_and_compact() {
        let pos = ChunkPos::new(3, -5);
        let range = HeightRange::OVERWORLD;
        let mut chunk = Chunk::new(pos, range);
        let stone = Block::from_name("minecraft:stone").unwrap().default_state();
        let dirt = Block::from_name("minecraft:dirt").unwrap().default_state();
        let grass = Block::from_name("minecraft:grass_block").unwrap().default_state();
        let oak_log = Block::from_name("minecraft:oak_log").unwrap().default_state();

        // Populate realistic multi-section terrain: bedrock/stone/dirt/grass + trees.
        for x in 0..16 {
            for z in 0..16 {
                for y in -64..60 {
                    chunk.set_block(BlockPos::new(x, y, z), stone);
                }
                for y in 60..63 {
                    chunk.set_block(BlockPos::new(x, y, z), dirt);
                }
                chunk.set_block(BlockPos::new(x, 63, z), grass);
                if (x + z) % 7 == 0 {
                    for y in 64..68 {
                        chunk.set_block(BlockPos::new(x, y, z), oak_log);
                    }
                }
            }
        }
        chunk.light_correct = true;
        chunk.last_update = 12345;
        chunk.inhabited_time = 678;
        chunk.light[0].sky = LightData::DataZero;
        chunk.light[1].sky = LightData::Filled(15);
        let mut custom_light = Box::new([0u8; LAYER_BYTES]);
        custom_light[0] = 0xAB;
        custom_light[2047] = 0x5F;
        chunk.light[2].block = LightData::Data(custom_light.into());
        let mut be = Compound::new();
        be.put_str("id", "minecraft:chest");
        be.put_int("x", 48);
        be.put_int("y", 64);
        be.put_int("z", -80);
        chunk.block_entities.push((BlockPos::new(48, 64, -80), be));
        chunk.extra.put_int("custom_marker", 42);
        chunk.block_ticks.push(SavedTick {
            name: "minecraft:water".into(),
            pos: BlockPos::new(48, 63, -80),
            delay: 5,
            priority: 0,
            extra: Some(std::sync::Arc::new(chunk.extra.clone())),
        });
        // Preserved unknown keys must ride the freeze/thaw too, or a
        // save after warming up would drop them.
        let mut section_unknown = Compound::new();
        section_unknown.put_str("dp_section_note", "cold-keep");
        chunk.set_section_extra(4, section_unknown);
        let mut blending_unknown = Compound::new();
        blending_unknown.put_long("dp_blend_note", 7);
        chunk.blending = Some(BlendingPacked {
            min_section: -4,
            max_section: 20,
            heights: None,
            extra: blending_unknown,
        });
        chunk.ensure_sky_sources();
        chunk.set_dirty(false);

        let mut before_wire = Vec::new();
        encode_chunk_packet_body(&chunk, &mut before_wire);

        let lc = LoadedChunk {
            chunk,
            unviewed_ticks: 19,
            status: ChunkStatus::Full,
            in_halo: true,
        };

        let mut store = ColdChunkStore::new();
        let compressed_bytes = store.insert_frozen(&lc).expect("freeze cold chunk");
        assert_eq!(store.len(), 1);
        assert_eq!(store.compressed_bytes(), compressed_bytes);
        // Realistic Overworld terrain should compress well below 12 KiB.
        assert!(
            compressed_bytes < 12 * 1024,
            "expected <12 KiB compressed cold chunk, got {compressed_bytes} B"
        );

        let thawed = store
            .take_thawed(pos)
            .expect("thaw cold chunk")
            .expect("chunk present");
        assert!(store.is_empty());
        assert_eq!(store.compressed_bytes(), 0);
        assert_eq!(thawed.unviewed_ticks, 19);
        assert_eq!(thawed.status, ChunkStatus::Full);
        assert!(thawed.in_halo);
        assert_eq!(thawed.chunk.last_update, 12345);
        assert_eq!(thawed.chunk.inhabited_time, 678);
        assert!(matches!(thawed.chunk.light[0].sky, LightData::DataZero));
        assert!(matches!(thawed.chunk.light[1].sky, LightData::Filled(15)));
        assert_eq!(thawed.chunk.light[2].block.get(0, 0, 0), 0xB);
        assert_eq!(thawed.chunk.block_entities.len(), 1);
        assert_eq!(thawed.chunk.extra.get_int("custom_marker"), Some(42));
        assert_eq!(thawed.chunk.block_ticks.len(), 1);
        assert_eq!(thawed.chunk.block_ticks[0].extra.as_ref().unwrap().get_int("custom_marker"), Some(42));
        assert_eq!(
            thawed.chunk.section_extra(4).and_then(|e| e.get_str("dp_section_note")),
            Some("cold-keep"),
            "preserved section keys survive freeze/thaw"
        );
        assert_eq!(
            thawed.chunk.blending.as_ref().and_then(|b| b.extra.get_long("dp_blend_note")),
            Some(7),
            "preserved blending keys survive freeze/thaw"
        );

        let mut after_wire = Vec::new();
        encode_chunk_packet_body(&thawed.chunk, &mut after_wire);
        assert_eq!(
            before_wire, after_wire,
            "cold chunk freeze/thaw must preserve wire packet encoding bit-for-bit"
        );
    }
}
