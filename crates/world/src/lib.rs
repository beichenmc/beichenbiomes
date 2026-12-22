//! `mc-world` — chunk model, Anvil I/O and chunk-packet encoding for
//! Minecraft 26.2 (protocol 776), overworld dimension (y -64..320).
//!
//! Ported from the 26.1.2 reference sources under `vanilla-reference`; each
//! module cites the vanilla classes it mirrors.

pub mod anvil;
pub mod bedrock_packet;
pub mod bits;
pub mod block_entity_update;
pub mod chunk;
pub mod container;
pub mod datafix;
mod codec;
pub mod heightmap;
pub mod light;
pub mod nbt_conv;
pub mod packet;
mod palette;
pub mod schematic;
pub mod section;

pub use anvil::{AnvilError, ChunkStore, ReadScratch, RegionCache, RegionFile};
pub use bedrock_packet::{
    BLOCK_UPDATE_NEIGHBOURS, BLOCK_UPDATE_NETWORK, BLOCK_UPDATE_NO_GRAPHICS, BLOCK_UPDATE_PRIORITY,
    BedrockBlockChange, BedrockSubChunkEntry, BedrockSubChunkRequest, BedrockWorldMapper,
    EncodedBedrockChunkPayload, HEIGHT_MAP_ALL_COPIED, HEIGHT_MAP_HAS_DATA, HEIGHT_MAP_NONE,
    HEIGHT_MAP_TOO_HIGH, HEIGHT_MAP_TOO_LOW, PKT_BEDROCK_BLOCK_ENTITY_DATA,
    PKT_BEDROCK_LEVEL_CHUNK, PKT_BEDROCK_SUB_CHUNK, PKT_BEDROCK_SUB_CHUNK_REQUEST,
    PKT_BEDROCK_UPDATE_BLOCK, PKT_BEDROCK_UPDATE_SUB_CHUNK_BLOCKS, SUB_CHUNK_RESULT_CHUNK_NOT_FOUND,
    SUB_CHUNK_RESULT_INDEX_OUT_OF_BOUNDS, SUB_CHUNK_RESULT_INVALID_DIMENSION,
    SUB_CHUNK_RESULT_PLAYER_NOT_FOUND, SUB_CHUNK_RESULT_SUCCESS, SUB_CHUNK_RESULT_SUCCESS_ALL_AIR,
    SUB_CHUNK_RESULT_UNDEFINED, SectionBlockObfuscator, convert_java_block_entity_to_bedrock,
    decode_bedrock_subchunk_request, encode_bedrock_block_entity_data, encode_bedrock_chunk_payload,
    encode_bedrock_level_chunk_body, encode_bedrock_level_chunk_subchunk_mode,
    encode_bedrock_subchunk_entry, encode_bedrock_subchunk_packet_body,
    encode_bedrock_update_block, encode_bedrock_update_block_pair,
    encode_bedrock_update_subchunk_blocks, frame_bedrock_chunk_packet,
};
pub use chunk::{Chunk, LIGHT_SECTIONS, MIN_LIGHT_SECTION, MIN_SECTION, MIN_Y, SECTIONS, WORLD_HEIGHT};
pub use container::{ContainerKind, PackScratch, PalettedContainer};
pub use heightmap::{Heightmap, HeightmapKind, HEIGHTMAP_KINDS};
pub use light::{pack_nibbles, layer_index, LightData, SectionLight, SkyLightSources, LevelLightEngine, LightLayer, LightWorld, DirtyLightSection, LAYER_BYTES};
pub use nbt_conv::{chunk_from_nbt, chunk_from_nbt_bytes, chunk_to_nbt, write_chunk_nbt_bytes, write_chunk_nbt_bytes_with_ticks, ChunkDecodeError, ChunkNbtError, DATA_VERSION};
pub use packet::encode_chunk_packet_body;
pub use section::Section;

/// Entries of the synced `minecraft:worldgen/biome` registry in network
/// order (`Registries.BIOME` = `worldgen/biome`, RegistryDataLoader's first
/// synchronized registry).
pub fn biome_entries() -> &'static [&'static str] {
    for &(name, entries) in mc_data::synced::REGISTRIES.iter() {
        if name == "minecraft:worldgen/biome" {
            return entries;
        }
    }
    // Should never happen — guarded by the BIOME_COUNT const assert.
    &[]
}

/// The datapack overlaid biome registry order (W11), installed at boot and
/// updated on `/reload` by a world that has terrain packs (`RegistrySet::biome_names()`).
/// Every biome id the worldgen produces is an index into this table, so the chunk
/// container's global width, the NBT biome palettes and the client
/// `RegistryData` packet must all agree with it.
static HAS_OVERLAID_BIOMES: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static OVERLAID_BIOMES: std::sync::RwLock<Option<&'static [String]>> =
    std::sync::RwLock::new(None);

/// Install (or update on `/reload`) the overlaid biome registry order (id → name).
/// No-ops if an identical table is already installed.
pub fn install_biome_names(names: Vec<String>) {
    let mut guard = OVERLAID_BIOMES.write().unwrap_or_else(|e| e.into_inner());
    if guard.is_some_and(|cur| cur == names.as_slice()) {
        return;
    }
    let leaked: &'static [String] = Box::leak(names.into_boxed_slice());
    *guard = Some(leaked);
    HAS_OVERLAID_BIOMES.store(true, std::sync::atomic::Ordering::Release);
}

/// Clear any overlaid biome registry order, restoring the static vanilla table.
pub fn clear_biome_names() {
    let mut guard = OVERLAID_BIOMES.write().unwrap_or_else(|e| e.into_inner());
    *guard = None;
    HAS_OVERLAID_BIOMES.store(false, std::sync::atomic::Ordering::Release);
}

/// The installed overlaid name table, `None` on the embedded vanilla path.
#[inline]
pub fn overlaid_biome_names() -> Option<&'static [String]> {
    if !HAS_OVERLAID_BIOMES.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    *OVERLAID_BIOMES.read().unwrap_or_else(|e| e.into_inner())
}

/// Registry name of an (overlaid) synced biome id (`None` when out of
/// range).
#[inline]
pub fn biome_name(id: u16) -> Option<&'static str> {
    if let Some(names) = overlaid_biome_names() {
        return names.get(id as usize).map(String::as_str);
    }
    biome_entries().get(id as usize).copied()
}

/// Number of entries in the synced `minecraft:worldgen/biome` registry (65
/// on 26.1.2 vanilla data, the overlaid count with datapack packs).
/// Resolved once — the lookup isn't const — and asserted non-zero so a
/// missing registry fails loudly at startup instead of silently shrinking
/// the biome container's global bit width.
pub static BIOME_COUNT: std::sync::LazyLock<usize> = std::sync::LazyLock::new(|| {
    let n = biome_entries().len();
    assert!(n > 0, "synced registry minecraft:worldgen/biome missing");
    n
});

/// The (overlaid) biome registry size.
#[inline]
pub fn biome_count() -> usize {
    match overlaid_biome_names() {
        Some(names) => names.len(),
        None => *BIOME_COUNT,
    }
}

/// Bits for the biome container's global configuration
/// (`ceil(log2(BIOME_COUNT))` — 7 for 65 biomes, 11 with Terralith's 1710
/// extra biomes).
#[inline]
pub fn biomes_global_bits() -> u8 {
    crate::container::ceil_log2(biome_count())
}


/// Resolve a biome registry name (`"minecraft:plains"` or bare `"plains"`) to
/// its synced (or datapack-overlaid) biome id.
#[inline]
pub fn biome_id(name: &str) -> Option<u16> {
    if let Some(names) = overlaid_biome_names() {
        if let Some(pos) = names.iter().position(|n| n == name) {
            return Some(pos as u16);
        }
        if !name.contains(':') {
            let full = format!("minecraft:{name}");
            return names.iter().position(|n| n == &full).map(|p| p as u16);
        }
        return None;
    }
    mc_data::synced::biome_id(name).or_else(|| {
        if name.contains(':') {
            None
        } else {
            mc_data::synced::biome_id(&format!("minecraft:{name}"))
        }
    })
}

/// `Biomes.PLAINS` holder → synced index (the default biome,
/// `PalettedContainerFactory.create`). `biome_id` isn't const, so resolve
/// once via `LazyLock`; the overlaid order re-resolves once on first use.
#[inline]
pub fn biome_plains() -> u16 {
    static PLAINS: std::sync::LazyLock<u16> =
        std::sync::LazyLock::new(|| mc_data::synced::biome_id("minecraft:plains").unwrap_or(0));
    match overlaid_biome_names() {
        Some(names) => names
            .iter()
            .position(|n| n == "minecraft:plains")
            .map(|i| i as u16)
            .unwrap_or(*PLAINS),
        None => *PLAINS,
    }
}
