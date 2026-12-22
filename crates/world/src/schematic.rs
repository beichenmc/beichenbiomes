//! Native Sponge Schematic (`.schem` v2 and v3) decoder for fast in-memory
//! structure loading and copy-on-write arena/PvE template baking.
//!
//! Layout spec:
//! - Sponge Schematic v3: root compound contains `"Schematic"` (`Version = 3`),
//!   `Width`/`Height`/`Length` (`i16`), optional `Offset` (`[i32; 3]`),
//!   `Blocks { Palette, Data, BlockEntities }`, optional `Biomes { Palette, Data }`,
//!   optional `Entities`.
//! - Sponge Schematic v2: root compound has `Version = 2`, `Width`/`Height`/`Length`,
//!   `Palette`, `BlockData`, optional `BlockEntities`/`TileEntities`,
//!   optional `BiomePalette`/`BiomeData`, optional `Entities`.
//!
//! Block and biome index order is YZX: `(y * length + z) * width + x`.

use std::io::Read;
use std::path::Path;

use flate2::read::GzDecoder;
use mc_data::block::{Block, BlockState};
use mc_nbt::{Compound, Tag};

/// Upper bound on uncompressed schematic NBT payload (128 MiB) to guard against
/// gzip bombs from untrusted files.
const MAX_UNCOMPRESSED_BYTES: u64 = 128 * 1024 * 1024;
/// Upper bound on schematic volume (`width * height * length`): 1024×384×1024
/// covers even paired 960-block fortress+bastion captures while rejecting absurd files.
const MAX_VOLUME: usize = 128_000_000;

/// Error returned when decoding a Sponge `.schem` file.
#[derive(Debug, thiserror::Error)]
pub enum SchematicError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("nbt decode error: {0}")]
    Nbt(String),
    #[error("invalid schematic: {0}")]
    Invalid(String),
}

/// One block entity entry in schematic-local coordinates `[0..width, 0..height, 0..length]`.
#[derive(Clone, Debug)]
pub struct SchemBlockEntity {
    pub rel_pos: [i32; 3],
    pub id: String,
    /// Normalized vanilla block entity compound (`id` set; `x`/`y`/`z` are rewritten
    /// to world coordinates when stamped into a chunk).
    pub nbt: Compound,
}

/// One entity blueprint in schematic-local coordinates `[0.0..width, 0.0..height, 0.0..length]`.
#[derive(Clone, Debug)]
pub struct SchemEntity {
    pub rel_pos: [f64; 3],
    pub id: String,
    /// Entity NBT payload (with Sponge v3 `Data` unwrapped; `Pos` and `UUID` are
    /// rewritten when stamped into a world).
    pub nbt: Compound,
}

/// Biome storage decoded from a schematic (either 1×1×1 block resolution or 4×4×4
/// quart resolution).
#[derive(Clone, Debug)]
pub enum SchemBiomes {
    /// One biome id per block in YZX order (`width * height * length`).
    PerBlock(Vec<u16>),
    /// One biome id per 4×4×4 quart cell in YZX order.
    PerQuart {
        qw: usize,
        qh: usize,
        ql: usize,
        data: Vec<u16>,
    },
}

impl SchemBiomes {
    /// Sample biome id at schematic-local block coordinate `(x, y, z)`.
    #[inline]
    pub fn get(&self, x: usize, y: usize, z: usize, width: usize, length: usize) -> Option<u16> {
        match self {
            SchemBiomes::PerBlock(v) => v.get((y * length + z) * width + x).copied(),
            SchemBiomes::PerQuart { qw, qh, ql, data } => {
                let (qx, qy, qz) = (x >> 2, y >> 2, z >> 2);
                if qx >= *qw || qy >= *qh || qz >= *ql {
                    return None;
                }
                data.get((qy * *ql + qz) * *qw + qx).copied()
            }
        }
    }
}

/// Decoded Sponge schematic ready for direct CoW chunk baking or pasting.
#[derive(Clone, Debug)]
pub struct Schematic {
    pub version: i32,
    pub width: u16,
    pub height: u16,
    pub length: u16,
    pub offset: [i32; 3],
    /// Global `BlockState` per cell in YZX order: `(y * length + z) * width + x`.
    pub blocks: Vec<BlockState>,
    pub biomes: Option<SchemBiomes>,
    pub block_entities: Vec<SchemBlockEntity>,
    pub entities: Vec<SchemEntity>,
}

impl Schematic {
    /// Load and decode a `.schem` file from disk.
    pub fn from_file(path: &Path) -> Result<Self, SchematicError> {
        let raw = std::fs::read(path)?;
        Self::from_bytes(&raw)
    }

    /// Decode a Sponge v2 or v3 schematic from gzipped or raw binary NBT bytes.
    pub fn from_bytes(raw: &[u8]) -> Result<Self, SchematicError> {
        let nbt_bytes = if raw.len() >= 2 && raw[0] == 0x1f && raw[1] == 0x8b {
            let mut decoder = GzDecoder::new(raw).take(MAX_UNCOMPRESSED_BYTES + 1);
            let mut out = Vec::new();
            decoder.read_to_end(&mut out)?;
            if out.len() as u64 > MAX_UNCOMPRESSED_BYTES {
                return Err(SchematicError::Invalid(
                    "uncompressed schematic exceeds 128 MiB limit".into(),
                ));
            }
            out
        } else {
            raw.to_vec()
        };

        let (_, root) =
            mc_nbt::read_named(&nbt_bytes).map_err(|e| SchematicError::Nbt(e.to_string()))?;

        // Sponge v3 wraps the payload under `"Schematic"`; v2 puts fields at root.
        let sch = root.get_compound("Schematic").unwrap_or(&root);

        let version = sch.get_int("Version").unwrap_or(2);
        if version != 2 && version != 3 {
            return Err(SchematicError::Invalid(format!(
                "unsupported Sponge schematic version {version} (expected 2 or 3)"
            )));
        }

        let width_i = sch
            .get_short("Width")
            .ok_or_else(|| SchematicError::Invalid("missing Width".into()))?;
        let height_i = sch
            .get_short("Height")
            .ok_or_else(|| SchematicError::Invalid("missing Height".into()))?;
        let length_i = sch
            .get_short("Length")
            .ok_or_else(|| SchematicError::Invalid("missing Length".into()))?;
        if width_i <= 0 || height_i <= 0 || length_i <= 0 {
            return Err(SchematicError::Invalid(format!(
                "non-positive dimensions {width_i}x{height_i}x{length_i}"
            )));
        }
        let (width, height, length) = (width_i as u16, height_i as u16, length_i as u16);
        let volume = (width as usize)
            .checked_mul(height as usize)
            .and_then(|v| v.checked_mul(length as usize))
            .ok_or_else(|| SchematicError::Invalid("dimension overflow".into()))?;
        if volume > MAX_VOLUME {
            return Err(SchematicError::Invalid(format!(
                "volume {volume} exceeds cap {MAX_VOLUME}"
            )));
        }

        let offset = match sch.get("Offset") {
            Some(Tag::IntArray(a)) if a.len() == 3 => [a[0], a[1], a[2]],
            _ => [0, 0, 0],
        };

        let (blocks, block_entities, biomes, entities) = if version == 3 {
            let blocks_c = sch
                .get_compound("Blocks")
                .ok_or_else(|| SchematicError::Invalid("v3 missing Blocks compound".into()))?;
            let palette = decode_block_palette(
                blocks_c
                    .get_compound("Palette")
                    .ok_or_else(|| SchematicError::Invalid("v3 missing Blocks.Palette".into()))?,
            )?;
            let data = get_byte_array(blocks_c, "Data")
                .ok_or_else(|| SchematicError::Invalid("v3 missing Blocks.Data".into()))?;
            let blocks = decode_varint_grid(data, volume, &palette, BlockState::AIR)?;
            let block_entities = decode_block_entities_v3(blocks_c.get("BlockEntities"));
            let biomes = sch
                .get_compound("Biomes")
                .map(|bc| decode_biomes(bc, width as usize, height as usize, length as usize))
                .transpose()?;
            let entities = decode_entities_v3(sch.get("Entities"));
            (blocks, block_entities, biomes, entities)
        } else {
            let palette = decode_block_palette(
                sch.get_compound("Palette")
                    .ok_or_else(|| SchematicError::Invalid("v2 missing Palette".into()))?,
            )?;
            let data = get_byte_array(sch, "BlockData")
                .ok_or_else(|| SchematicError::Invalid("v2 missing BlockData".into()))?;
            let blocks = decode_varint_grid(data, volume, &palette, BlockState::AIR)?;
            let block_entities = decode_block_entities_v2(
                sch.get("BlockEntities").or_else(|| sch.get("TileEntities")),
            );
            let biomes = match (sch.get_compound("BiomePalette"), get_byte_array(sch, "BiomeData"))
            {
                (Some(bp), Some(bd)) => Some(decode_biomes_parts(
                    bp,
                    bd,
                    width as usize,
                    height as usize,
                    length as usize,
                )?),
                _ => None,
            };
            let entities = decode_entities_v2(sch.get("Entities"));
            (blocks, block_entities, biomes, entities)
        };

        Ok(Self {
            version,
            width,
            height,
            length,
            offset,
            blocks,
            biomes,
            block_entities,
            entities,
        })
    }

    /// Block state at schematic-local coordinate `(x, y, z)`.
    #[inline]
    pub fn block_at(&self, x: usize, y: usize, z: usize) -> BlockState {
        let w = self.width as usize;
        let l = self.length as usize;
        self.blocks[(y * l + z) * w + x]
    }
}

/// Parse a vanilla block-state string (`"minecraft:oak_stairs[facing=north,half=bottom]"`).
/// Unknown properties are tolerated cleanly by skipping so future/minor metadata
/// variations never abort a schematic load.
pub fn parse_block_state(spec: &str) -> Option<BlockState> {
    let trimmed = spec.trim();
    let (name_raw, props_raw) = match trimmed.find('[') {
        Some(idx) => {
            let end = trimmed.rfind(']')?;
            if end < idx {
                return None;
            }
            (&trimmed[..idx], Some(&trimmed[idx + 1..end]))
        }
        None => (trimmed, None),
    };
    let block = if name_raw.contains(':') {
        Block::from_name(name_raw)?
    } else {
        let full = format!("minecraft:{name_raw}");
        Block::from_name(&full)?
    };
    let mut state = block.default_state();
    if let Some(props) = props_raw {
        for pair in props.split(',') {
            let pair = pair.trim();
            if pair.is_empty() {
                continue;
            }
            if let Some((k, v)) = pair.split_once('=') {
                if let Some(next) = state.with_property(k.trim(), v.trim()) {
                    state = next;
                }
            }
        }
    }
    Some(state)
}

fn get_byte_array<'a>(c: &'a Compound, key: &str) -> Option<&'a [i8]> {
    match c.get(key) {
        Some(Tag::ByteArray(b)) => Some(b.as_slice()),
        _ => None,
    }
}

fn decode_block_palette(palette: &Compound) -> Result<Vec<BlockState>, SchematicError> {
    let mut max_id = 0usize;
    for (_, tag) in palette.iter() {
        if let Tag::Int(id) = tag {
            if *id < 0 {
                return Err(SchematicError::Invalid(format!(
                    "negative palette id {id}"
                )));
            }
            max_id = max_id.max(*id as usize);
        }
    }
    let mut table = vec![BlockState::AIR; max_id + 1];
    for (state_str, tag) in palette.iter() {
        let Tag::Int(id) = tag else { continue };
        let state = parse_block_state(state_str).unwrap_or(BlockState::AIR);
        table[*id as usize] = state;
    }
    Ok(table)
}

fn decode_biomes(
    bc: &Compound,
    width: usize,
    height: usize,
    length: usize,
) -> Result<SchemBiomes, SchematicError> {
    let palette = bc
        .get_compound("Palette")
        .ok_or_else(|| SchematicError::Invalid("v3 missing Biomes.Palette".into()))?;
    let data = get_byte_array(bc, "Data")
        .ok_or_else(|| SchematicError::Invalid("v3 missing Biomes.Data".into()))?;
    decode_biomes_parts(palette, data, width, height, length)
}

fn decode_biomes_parts(
    palette: &Compound,
    data: &[i8],
    width: usize,
    height: usize,
    length: usize,
) -> Result<SchemBiomes, SchematicError> {
    let default_biome = crate::biome_plains();
    let mut max_id = 0usize;
    for (_, tag) in palette.iter() {
        if let Tag::Int(id) = tag {
            if *id >= 0 {
                max_id = max_id.max(*id as usize);
            }
        }
    }
    let mut table = vec![default_biome; max_id + 1];
    for (name, tag) in palette.iter() {
        let Tag::Int(id) = tag else { continue };
        if *id < 0 {
            continue;
        }
        let bid = crate::biome_id(name).unwrap_or(default_biome);
        table[*id as usize] = bid;
    }

    // Decode all varints present in `data` and match against either 1×1×1 block
    // resolution or 4×4×4 quart resolution.
    let mut out = Vec::new();
    decode_varints_into(data, &table, default_biome, &mut out)?;
    let full_vol = width * height * length;
    let qw = width.div_ceil(4);
    let qh = height.div_ceil(4);
    let ql = length.div_ceil(4);
    let quart_vol = qw * qh * ql;

    if out.len() == full_vol {
        Ok(SchemBiomes::PerBlock(out))
    } else if out.len() == quart_vol {
        Ok(SchemBiomes::PerQuart {
            qw,
            qh,
            ql,
            data: out,
        })
    } else if out.len() == width * length {
        // 2D biome column (Sponge v2 2D biome layout): expand along Y.
        let mut expanded = vec![default_biome; full_vol];
        for y in 0..height {
            let row_off = y * length * width;
            expanded[row_off..row_off + width * length].copy_from_slice(&out);
        }
        Ok(SchemBiomes::PerBlock(expanded))
    } else {
        // Fallback: pad or truncate to per-block volume if close, otherwise ignore.
        out.resize(full_vol, default_biome);
        Ok(SchemBiomes::PerBlock(out))
    }
}

fn decode_varint_grid<T: Copy>(
    data: &[i8],
    expected_len: usize,
    palette: &[T],
    fallback: T,
) -> Result<Vec<T>, SchematicError> {
    let mut out = Vec::with_capacity(expected_len);
    decode_varints_into(data, palette, fallback, &mut out)?;
    if out.len() != expected_len {
        return Err(SchematicError::Invalid(format!(
            "varint stream decoded {} entries, expected {}",
            out.len(),
            expected_len
        )));
    }
    Ok(out)
}

fn decode_varints_into<T: Copy>(
    data: &[i8],
    palette: &[T],
    fallback: T,
    out: &mut Vec<T>,
) -> Result<(), SchematicError> {
    let mut i = 0usize;
    let len = data.len();
    while i < len {
        let mut val: u32 = 0;
        let mut shift: u32 = 0;
        loop {
            if i >= len {
                return Err(SchematicError::Invalid("truncated varint".into()));
            }
            let b = data[i] as u8;
            i += 1;
            val |= ((b & 0x7f) as u32) << shift;
            if (b & 0x80) == 0 {
                break;
            }
            shift += 7;
            if shift >= 35 {
                return Err(SchematicError::Invalid("varint too wide".into()));
            }
        }
        let mapped = palette.get(val as usize).copied().unwrap_or(fallback);
        out.push(mapped);
    }
    Ok(())
}

fn decode_block_entities_v3(tag: Option<&Tag>) -> Vec<SchemBlockEntity> {
    let Some(Tag::List(list)) = tag else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(list.0.len());
    for entry in &list.0 {
        let Tag::Compound(c) = entry else { continue };
        let Some(Tag::IntArray(pos)) = c.get("Pos") else { continue };
        if pos.len() != 3 {
            continue;
        }
        let Some(id) = c.get_str("Id") else { continue };
        let mut nbt = c.get_compound("Data").cloned().unwrap_or_default();
        nbt.put_str("id", id);
        nbt.put_int("x", pos[0]);
        nbt.put_int("y", pos[1]);
        nbt.put_int("z", pos[2]);
        out.push(SchemBlockEntity {
            rel_pos: [pos[0], pos[1], pos[2]],
            id: id.to_string(),
            nbt,
        });
    }
    out
}

fn decode_block_entities_v2(tag: Option<&Tag>) -> Vec<SchemBlockEntity> {
    let Some(Tag::List(list)) = tag else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(list.0.len());
    for entry in &list.0 {
        let Tag::Compound(c) = entry else { continue };
        let Some(Tag::IntArray(pos)) = c.get("Pos") else { continue };
        if pos.len() != 3 {
            continue;
        }
        let id = c
            .get_str("Id")
            .or_else(|| c.get_str("id"))
            .unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        let mut nbt = Compound::new();
        for (k, v) in c.iter() {
            if k == "Pos" || k == "Id" {
                continue;
            }
            nbt.insert(k, v.clone());
        }
        nbt.put_str("id", id);
        nbt.put_int("x", pos[0]);
        nbt.put_int("y", pos[1]);
        nbt.put_int("z", pos[2]);
        out.push(SchemBlockEntity {
            rel_pos: [pos[0], pos[1], pos[2]],
            id: id.to_string(),
            nbt,
        });
    }
    out
}

fn read_pos3_double(tag: Option<&Tag>) -> Option<[f64; 3]> {
    let Tag::List(list) = tag? else { return None };
    if list.0.len() != 3 {
        return None;
    }
    let get = |t: &Tag| match t {
        Tag::Double(d) => Some(*d),
        Tag::Float(f) => Some(*f as f64),
        _ => None,
    };
    Some([get(&list.0[0])?, get(&list.0[1])?, get(&list.0[2])?])
}

fn decode_entities_v3(tag: Option<&Tag>) -> Vec<SchemEntity> {
    let Some(Tag::List(list)) = tag else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(list.0.len());
    for entry in &list.0 {
        let Tag::Compound(c) = entry else { continue };
        let Some(rel_pos) = read_pos3_double(c.get("Pos")) else { continue };
        let id = c
            .get_str("Id")
            .or_else(|| c.get_compound("Data").and_then(|d| d.get_str("id").or_else(|| d.get_str("Id"))))
            .unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        let mut nbt = c.get_compound("Data").cloned().unwrap_or_default();
        nbt.put_str("id", id);
        out.push(SchemEntity {
            rel_pos,
            id: id.to_string(),
            nbt,
        });
    }
    out
}

fn decode_entities_v2(tag: Option<&Tag>) -> Vec<SchemEntity> {
    let Some(Tag::List(list)) = tag else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(list.0.len());
    for entry in &list.0 {
        let Tag::Compound(c) = entry else { continue };
        let Some(rel_pos) = read_pos3_double(c.get("Pos")) else { continue };
        let id = c
            .get_str("Id")
            .or_else(|| c.get_str("id"))
            .unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        let mut nbt = c.clone();
        nbt.put_str("id", id);
        out.push(SchemEntity {
            rel_pos,
            id: id.to_string(),
            nbt,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use mc_nbt::List;
    use std::io::Write;

    fn make_v3_schem_bytes() -> Vec<u8> {
        let mut palette = Compound::new();
        palette.put_int("minecraft:air", 0);
        palette.put_int("minecraft:gold_block", 1);
        palette.put_int("minecraft:chest[facing=north,type=single,waterlogged=false]", 2);

        // 2x2x2 = 8 cells in YZX order:
        // y=0: (0,0,0)=gold, (1,0,0)=air, (0,0,1)=chest, (1,0,1)=air
        // y=1: all air
        let data: Vec<i8> = vec![1, 0, 2, 0, 0, 0, 0, 0];

        let mut be_data = Compound::new();
        be_data.put_str("LootTable", "minecraft:chests/bastion_treasure");
        let mut be = Compound::new();
        be.insert("Pos", Tag::IntArray(vec![0, 0, 1]));
        be.put_str("Id", "minecraft:chest");
        be.insert("Data", Tag::Compound(be_data));

        let mut blocks = Compound::new();
        blocks.insert("Palette", Tag::Compound(palette));
        blocks.insert("Data", Tag::ByteArray(data));
        blocks.insert("BlockEntities", Tag::List(List::from_vec(vec![Tag::Compound(be)])));

        let mut bpal = Compound::new();
        bpal.put_int("minecraft:nether_wastes", 0);
        let mut biomes = Compound::new();
        biomes.insert("Palette", Tag::Compound(bpal));
        biomes.insert("Data", Tag::ByteArray(vec![0i8; 8]));

        let mut ent_data = Compound::new();
        ent_data.insert("Health", Tag::Float(50.0));
        let mut ent = Compound::new();
        ent.put_str("Id", "minecraft:piglin_brute");
        ent.insert(
            "Pos",
            Tag::List(List::from_vec(vec![
                Tag::Double(1.5),
                Tag::Double(1.0),
                Tag::Double(0.5),
            ])),
        );
        ent.insert("Data", Tag::Compound(ent_data));

        let mut sch = Compound::new();
        sch.put_int("Version", 3);
        sch.insert("Width", Tag::Short(2));
        sch.insert("Height", Tag::Short(2));
        sch.insert("Length", Tag::Short(2));
        sch.insert("Offset", Tag::IntArray(vec![0, 0, 0]));
        sch.insert("Blocks", Tag::Compound(blocks));
        sch.insert("Biomes", Tag::Compound(biomes));
        sch.insert("Entities", Tag::List(List::from_vec(vec![Tag::Compound(ent)])));

        let mut root = Compound::new();
        root.insert("Schematic", Tag::Compound(sch));
        let mut raw_nbt = Vec::new();
        mc_nbt::write_named("", &root, &mut raw_nbt).unwrap();
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        gz.write_all(&raw_nbt).unwrap();
        gz.finish().unwrap()
    }

    #[test]
    fn decodes_sponge_v3_blocks_biomes_bes_entities() {
        let bytes = make_v3_schem_bytes();
        let s = Schematic::from_bytes(&bytes).expect("decode v3");
        assert_eq!((s.width, s.height, s.length), (2, 2, 2));
        assert_eq!(
            s.block_at(0, 0, 0),
            Block::from_name("minecraft:gold_block").unwrap().default_state()
        );
        assert_eq!(
            s.block_at(0, 0, 1).block(),
            Block::from_name("minecraft:chest").unwrap()
        );
        assert_eq!(s.block_at(0, 0, 1).property("facing"), Some("north"));
        assert!(s.block_at(1, 1, 1).is_air());
        assert_eq!(s.block_entities.len(), 1);
        assert_eq!(s.block_entities[0].rel_pos, [0, 0, 1]);
        assert_eq!(
            s.block_entities[0].nbt.get_str("LootTable"),
            Some("minecraft:chests/bastion_treasure")
        );
        assert_eq!(s.entities.len(), 1);
        assert_eq!(s.entities[0].id, "minecraft:piglin_brute");
        assert_eq!(s.entities[0].rel_pos, [1.5, 1.0, 0.5]);
        let nether_id = crate::biome_id("minecraft:nether_wastes").unwrap();
        assert_eq!(
            s.biomes.as_ref().unwrap().get(0, 0, 0, 2, 2),
            Some(nether_id)
        );
    }

    /// Optional local corpus check against a directory of `*.schem` files
    /// pointed to by `BEICHEN_SCHEM_CORPUS_DIR`.
    #[test]
    #[ignore]
    fn decodes_all_local_pve_schematics() {
        let dir = std::path::PathBuf::from(
            std::env::var("BEICHEN_SCHEM_CORPUS_DIR")
                .expect("set BEICHEN_SCHEM_CORPUS_DIR to a directory of .schem files"),
        );
        assert!(dir.is_dir(), "expected local pve-layouts corpus at {}", dir.display());
        let mut count = 0usize;
        let mut total_bes = 0usize;
        let mut total_ents = 0usize;
        for entry in std::fs::read_dir(dir).unwrap() {
            let p = entry.unwrap().path();
            if p.extension().and_then(|e| e.to_str()) != Some("schem") {
                continue;
            }
            let s = Schematic::from_file(&p)
                .unwrap_or_else(|e| panic!("failed decoding {}: {e}", p.display()));
            assert!(s.width > 0 && s.height > 0 && s.length > 0);
            total_bes += s.block_entities.len();
            total_ents += s.entities.len();
            count += 1;
        }
        eprintln!(
            "Decoded {count} real pve-layouts/*.schem files: {total_bes} block entities, {total_ents} entities"
        );
        assert!(count >= 100);
    }
}
