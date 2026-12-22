//! Binary codec for `.bcarena` (content-addressed base terrain chunks) and
//! `.bcreplay` (header + roster + bidirectional block deltas + 20 Hz player
//! poses + combat/border events + projectiles + 10 Hz PvE mobs + milestone
//! markers + JSON metadata + optional embedded arena).

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use sha2::{Digest, Sha256};
use thiserror::Error;

pub const BCARENA_MAGIC: [u8; 4] = *b"BCAR";
pub const BCREPLAY_MAGIC: [u8; 4] = *b"BCRP";
/// Standalone and embedded terrain snapshots are versioned independently.
pub const ARENA_VERSION: u16 = 7;
/// Legacy single-stream BCRP writer, also used inside indexed archives.
pub const FORMAT_VERSION: u16 = 7;
pub const ARCHIVE_VERSION: u16 = 8;
pub const SECTION_VOXELS: usize = 16 * 16 * 16;

/// Power-of-two bits-per-voxel used by v7+ bit-packed [`ArenaSection`] palette
/// indices (`0`, `1`, `2`, `4`, `8`, or `16`). Every non-zero width divides 8
/// (or is 16), so packed byte length is exact: `(SECTION_VOXELS * bits) / 8`.
#[inline]
pub const fn arena_bits_per_entry(pal_len: usize) -> u8 {
    match pal_len {
        0..=1 => 0,
        2 => 1,
        3..=4 => 2,
        5..=16 => 4,
        17..=256 => 8,
        _ => 16,
    }
}
/// Survival inventory slot count recorded in v6 replays:
/// `0..9` = hotbar, `9..36` = main inventory, `36..40` = armor `[helmet, chest, legs, boots]`, `40` = offhand.
pub const INV_SLOTS: usize = 41;

/// Bit flags carried by each [`ItemMetaEntry`].
pub mod item_meta_flags {
    /// Item renders with an enchantment glint shimmer.
    pub const GLINT: u8 = 1 << 0;
}

/// Logical world slots carried by multi-dimension replays.
pub mod dimension {
    pub const OVERWORLD: u8 = 0;
    pub const NETHER: u8 = 1;
    pub const END: u8 = 2;
    /// An additional captured world, not a fourth worldgen seed.
    pub const LOBBY: u8 = 3;

    #[inline]
    pub const fn clamp(dim: u8) -> u8 {
        if dim <= LOBBY { dim } else { OVERWORLD }
    }

    #[inline]
    pub const fn name(dim: u8) -> &'static str {
        match dim {
            NETHER => "nether",
            END => "end",
            LOBBY => "lobby",
            _ => "overworld",
        }
    }

    pub fn from_name(raw: &str) -> u8 {
        let lower = raw.trim().to_ascii_lowercase();
        let s = lower.strip_prefix("minecraft:").unwrap_or(&lower);
        if s == "the_nether" || s == "nether" || s.ends_with("_nether") {
            NETHER
        } else if s == "the_end" || s == "end" || s.ends_with("_the_end") || s.ends_with("_end") {
            END
        } else if s == "lobby" {
            LOBBY
        } else {
            OVERWORLD
        }
    }
}

/// Bit flags carried by each [`PoseSample`].
pub mod pose_flags {
    pub const ALIVE: u16 = 1 << 0;
    pub const SPECTATOR: u16 = 1 << 1;
    pub const SNEAKING: u16 = 1 << 2;
    pub const SPRINTING: u16 = 1 << 3;
    pub const SWINGING: u16 = 1 << 4;
    pub const USING_ITEM: u16 = 1 << 5;
    pub const ON_FIRE: u16 = 1 << 6;
    pub const ON_GROUND: u16 = 1 << 7;
    /// Active item being used is in the off-hand (e.g., off-hand shield block).
    pub const USING_OFFHAND: u16 = 1 << 8;
    /// Player recently took damage (red hurt flash + body tilt).
    pub const HURT: u16 = 1 << 9;
    /// 2-bit logical world slot (Overworld, Nether, End, Lobby) in bits 10..=11.
    /// Zero in v1..=v4 replays so legacy single-dimension poses remain untouched.
    pub const DIM_SHIFT: u16 = 10;
    pub const DIM_MASK: u16 = 0b11 << DIM_SHIFT;
    /// Player is riding a vehicle (boat, minecart, horse, etc.).
    pub const RIDING: u16 = 1 << 12;

    #[inline]
    pub const fn with_dim(flags: u16, dim: u8) -> u16 {
        (flags & !DIM_MASK) | ((super::dimension::clamp(dim) as u16) << DIM_SHIFT)
    }

    #[inline]
    pub const fn dim_of(flags: u16) -> u8 {
        ((flags & DIM_MASK) >> DIM_SHIFT) as u8
    }
}

/// Compact transient PvP/PvE projectile / entity kind IDs.
pub mod projectile_kind {
    pub const ARROW: u8 = 1;
    pub const SPECTRAL_ARROW: u8 = 2;
    pub const TRIDENT: u8 = 3;
    pub const ENDER_PEARL: u8 = 4;
    pub const SNOWBALL: u8 = 5;
    pub const EGG: u8 = 6;
    pub const SPLASH_POTION: u8 = 7;
    pub const WIND_CHARGE: u8 = 8;
    pub const PRIMED_TNT: u8 = 9;
    pub const FISHING_BOBBER: u8 = 10;
    pub const FIREBALL: u8 = 11;
    pub const SMALL_FIREBALL: u8 = 12;
    pub const SHULKER_BULLET: u8 = 13;
    pub const DRAGON_FIREBALL: u8 = 14;
}

/// Bit flags carried by each [`MobSample`].
pub mod mob_flags {
    pub const HURT: u8 = 1 << 0;
    pub const BABY: u8 = 1 << 1;
    pub const ON_FIRE: u8 = 1 << 2;
    pub const DEAD: u8 = 1 << 3;
    /// Boat left paddle stroking (for boat entities).
    pub const PADDLE_LEFT: u8 = 1 << 4;
    /// Boat right paddle stroking (for boat entities).
    pub const PADDLE_RIGHT: u8 = 1 << 5;
}

/// Compact PvE/UHC mob and vehicle kind IDs shared between the Rust recorder and JS/WASM viewer.
pub mod mob_kind {
    pub const GENERIC: u16 = 0;
    pub const PIGLIN: u16 = 1;
    pub const PIGLIN_BRUTE: u16 = 2;
    pub const HOGLIN: u16 = 3;
    pub const ZOMBIFIED_PIGLIN: u16 = 4;
    pub const MAGMA_CUBE: u16 = 5;
    pub const BLAZE: u16 = 6;
    pub const WITHER_SKELETON: u16 = 7;
    pub const SKELETON: u16 = 8;
    pub const GHAST: u16 = 9;
    pub const GUARDIAN: u16 = 10;
    pub const ELDER_GUARDIAN: u16 = 11;
    pub const WARDEN: u16 = 12;
    pub const BREEZE: u16 = 13;
    pub const BOGGED: u16 = 14;
    pub const ZOMBIE: u16 = 15;
    pub const HUSK: u16 = 16;
    pub const STRAY: u16 = 17;
    pub const SPIDER: u16 = 18;
    pub const CAVE_SPIDER: u16 = 19;
    pub const SILVERFISH: u16 = 20;
    pub const SHULKER: u16 = 21;
    pub const ENDERMAN: u16 = 22;
    pub const ENDER_DRAGON: u16 = 23;
    pub const ENDERMITE: u16 = 24;
    pub const IRON_GOLEM: u16 = 25;
    pub const VILLAGER: u16 = 26;
    pub const SLIME: u16 = 27;
    pub const CREEPER: u16 = 28;
    pub const PILLAGER: u16 = 29;
    pub const VINDICATOR: u16 = 30;
    pub const EVOKER: u16 = 31;
    pub const WITCH: u16 = 32;
    // Overworld passive & additional hostile mobs (33..=64)
    pub const COW: u16 = 33;
    pub const PIG: u16 = 34;
    pub const SHEEP: u16 = 35;
    pub const CHICKEN: u16 = 36;
    pub const HORSE: u16 = 37;
    pub const DONKEY: u16 = 38;
    pub const MULE: u16 = 39;
    pub const WOLF: u16 = 40;
    pub const FOX: u16 = 41;
    pub const RABBIT: u16 = 42;
    pub const SQUID: u16 = 43;
    pub const GLOW_SQUID: u16 = 44;
    pub const BAT: u16 = 45;
    pub const BEE: u16 = 46;
    pub const GOAT: u16 = 47;
    pub const LLAMA: u16 = 48;
    pub const CAT: u16 = 49;
    pub const OCELOT: u16 = 50;
    pub const TURTLE: u16 = 51;
    pub const DOLPHIN: u16 = 52;
    pub const COD: u16 = 53;
    pub const SALMON: u16 = 54;
    pub const FROG: u16 = 55;
    pub const POLAR_BEAR: u16 = 56;
    pub const PANDA: u16 = 57;
    pub const MOOSHROOM: u16 = 58;
    pub const DROWNED: u16 = 59;
    pub const PHANTOM: u16 = 60;
    pub const CAMEL: u16 = 61;
    pub const ARMADILLO: u16 = 62;
    pub const PARROT: u16 = 63;
    pub const STRIDER: u16 = 64;
    // Rideable Boats & Chest Boats (70..=91)
    pub const OAK_BOAT: u16 = 70;
    pub const SPRUCE_BOAT: u16 = 71;
    pub const BIRCH_BOAT: u16 = 72;
    pub const JUNGLE_BOAT: u16 = 73;
    pub const ACACIA_BOAT: u16 = 74;
    pub const DARK_OAK_BOAT: u16 = 75;
    pub const MANGROVE_BOAT: u16 = 76;
    pub const CHERRY_BOAT: u16 = 77;
    pub const PALE_OAK_BOAT: u16 = 78;
    pub const BAMBOO_RAFT: u16 = 79;
    pub const POPLAR_BOAT: u16 = 80;
    pub const OAK_CHEST_BOAT: u16 = 81;
    pub const SPRUCE_CHEST_BOAT: u16 = 82;
    pub const BIRCH_CHEST_BOAT: u16 = 83;
    pub const JUNGLE_CHEST_BOAT: u16 = 84;
    pub const ACACIA_CHEST_BOAT: u16 = 85;
    pub const DARK_OAK_CHEST_BOAT: u16 = 86;
    pub const MANGROVE_CHEST_BOAT: u16 = 87;
    pub const CHERRY_CHEST_BOAT: u16 = 88;
    pub const PALE_OAK_CHEST_BOAT: u16 = 89;
    pub const BAMBOO_CHEST_RAFT: u16 = 90;
    pub const POPLAR_CHEST_BOAT: u16 = 91;

    /// Returns true if `kind` represents a boat or raft vehicle entity.
    #[inline]
    pub const fn is_boat(kind: u16) -> bool {
        kind >= OAK_BOAT && kind <= POPLAR_CHEST_BOAT
    }

    /// Map a Minecraft boat/raft entity type name (e.g. `"minecraft:oak_boat"`)
    /// to its compact `mob_kind` ID. Defaults unknown boat variants to `OAK_BOAT`.
    pub fn from_boat_type_name(raw: &str) -> u16 {
        let s = raw.strip_prefix("minecraft:").unwrap_or(raw);
        match s {
            "oak_boat" => OAK_BOAT,
            "spruce_boat" => SPRUCE_BOAT,
            "birch_boat" => BIRCH_BOAT,
            "jungle_boat" => JUNGLE_BOAT,
            "acacia_boat" => ACACIA_BOAT,
            "dark_oak_boat" => DARK_OAK_BOAT,
            "mangrove_boat" => MANGROVE_BOAT,
            "cherry_boat" => CHERRY_BOAT,
            "pale_oak_boat" => PALE_OAK_BOAT,
            "bamboo_raft" => BAMBOO_RAFT,
            "poplar_boat" => POPLAR_BOAT,
            "oak_chest_boat" => OAK_CHEST_BOAT,
            "spruce_chest_boat" => SPRUCE_CHEST_BOAT,
            "birch_chest_boat" => BIRCH_CHEST_BOAT,
            "jungle_chest_boat" => JUNGLE_CHEST_BOAT,
            "acacia_chest_boat" => ACACIA_CHEST_BOAT,
            "dark_oak_chest_boat" => DARK_OAK_CHEST_BOAT,
            "mangrove_chest_boat" => MANGROVE_CHEST_BOAT,
            "cherry_chest_boat" => CHERRY_CHEST_BOAT,
            "pale_oak_chest_boat" => PALE_OAK_CHEST_BOAT,
            "bamboo_chest_raft" => BAMBOO_CHEST_RAFT,
            "poplar_chest_boat" => POPLAR_CHEST_BOAT,
            _ if s.contains("chest") => OAK_CHEST_BOAT,
            _ => OAK_BOAT,
        }
    }

    /// Map a Minecraft entity type name (e.g. `"piglin_brute"` or `"minecraft:blaze"`)
    /// to a compact `mob_kind` ID. Returns `None` for non-mob entities.
    pub fn from_type_name(raw: &str) -> Option<u16> {
        let s = raw.strip_prefix("minecraft:").unwrap_or(raw);
        let id = match s {
            "piglin" => PIGLIN,
            "piglin_brute" => PIGLIN_BRUTE,
            "hoglin" | "zoglin" => HOGLIN,
            "zombified_piglin" => ZOMBIFIED_PIGLIN,
            "magma_cube" => MAGMA_CUBE,
            "blaze" => BLAZE,
            "wither_skeleton" => WITHER_SKELETON,
            "skeleton" => SKELETON,
            "ghast" => GHAST,
            "guardian" => GUARDIAN,
            "elder_guardian" => ELDER_GUARDIAN,
            "warden" => WARDEN,
            "breeze" => BREEZE,
            "bogged" => BOGGED,
            "zombie" | "zombie_villager" => ZOMBIE,
            "drowned" => DROWNED,
            "husk" => HUSK,
            "stray" => STRAY,
            "spider" => SPIDER,
            "cave_spider" => CAVE_SPIDER,
            "silverfish" => SILVERFISH,
            "shulker" => SHULKER,
            "enderman" => ENDERMAN,
            "ender_dragon" => ENDER_DRAGON,
            "endermite" => ENDERMITE,
            "iron_golem" => IRON_GOLEM,
            "villager" | "wandering_trader" => VILLAGER,
            "slime" => SLIME,
            "creeper" => CREEPER,
            "pillager" => PILLAGER,
            "vindicator" | "ravager" => VINDICATOR,
            "evoker" | "vex" | "illusioner" => EVOKER,
            "witch" => WITCH,
            "cow" => COW,
            "pig" => PIG,
            "sheep" => SHEEP,
            "chicken" => CHICKEN,
            "horse" | "skeleton_horse" | "zombie_horse" => HORSE,
            "donkey" => DONKEY,
            "mule" => MULE,
            "wolf" => WOLF,
            "fox" => FOX,
            "rabbit" => RABBIT,
            "squid" => SQUID,
            "glow_squid" => GLOW_SQUID,
            "bat" => BAT,
            "bee" => BEE,
            "goat" => GOAT,
            "llama" | "trader_llama" => LLAMA,
            "cat" => CAT,
            "ocelot" => OCELOT,
            "turtle" => TURTLE,
            "dolphin" => DOLPHIN,
            "cod" => COD,
            "salmon" => SALMON,
            "frog" => FROG,
            "polar_bear" => POLAR_BEAR,
            "panda" => PANDA,
            "mooshroom" => MOOSHROOM,
            "phantom" => PHANTOM,
            "camel" => CAMEL,
            "armadillo" => ARMADILLO,
            "parrot" => PARROT,
            "strider" => STRIDER,
            _ => return None,
        };
        Some(id)
    }

    pub fn name(kind: u16) -> &'static str {
        match kind {
            PIGLIN => "Piglin",
            PIGLIN_BRUTE => "Piglin Brute",
            HOGLIN => "Hoglin",
            ZOMBIFIED_PIGLIN => "Zombified Piglin",
            MAGMA_CUBE => "Magma Cube",
            BLAZE => "Blaze",
            WITHER_SKELETON => "Wither Skeleton",
            SKELETON => "Skeleton",
            GHAST => "Ghast",
            GUARDIAN => "Guardian",
            ELDER_GUARDIAN => "Elder Guardian",
            WARDEN => "Warden",
            BREEZE => "Breeze",
            BOGGED => "Bogged",
            ZOMBIE => "Zombie",
            HUSK => "Husk",
            STRAY => "Stray",
            SPIDER => "Spider",
            CAVE_SPIDER => "Cave Spider",
            SILVERFISH => "Silverfish",
            SHULKER => "Shulker",
            ENDERMAN => "Enderman",
            ENDER_DRAGON => "Ender Dragon",
            ENDERMITE => "Endermite",
            IRON_GOLEM => "Iron Golem",
            VILLAGER => "Villager",
            SLIME => "Slime",
            CREEPER => "Creeper",
            PILLAGER => "Pillager",
            VINDICATOR => "Vindicator",
            EVOKER => "Evoker",
            WITCH => "Witch",
            COW => "Cow",
            PIG => "Pig",
            SHEEP => "Sheep",
            CHICKEN => "Chicken",
            HORSE => "Horse",
            DONKEY => "Donkey",
            MULE => "Mule",
            WOLF => "Wolf",
            FOX => "Fox",
            RABBIT => "Rabbit",
            SQUID => "Squid",
            GLOW_SQUID => "Glow Squid",
            BAT => "Bat",
            BEE => "Bee",
            GOAT => "Goat",
            LLAMA => "Llama",
            CAT => "Cat",
            OCELOT => "Ocelot",
            TURTLE => "Turtle",
            DOLPHIN => "Dolphin",
            COD => "Cod",
            SALMON => "Salmon",
            FROG => "Frog",
            POLAR_BEAR => "Polar Bear",
            PANDA => "Panda",
            MOOSHROOM => "Mooshroom",
            DROWNED => "Drowned",
            PHANTOM => "Phantom",
            CAMEL => "Camel",
            ARMADILLO => "Armadillo",
            PARROT => "Parrot",
            STRIDER => "Strider",
            OAK_BOAT..=POPLAR_BOAT => "Boat",
            OAK_CHEST_BOAT..=POPLAR_CHEST_BOAT => "Chest Boat",
            _ => "Mob",
        }
    }
}

#[derive(Debug, Error)]
pub enum ReplayError {
    #[error("invalid replay: {0}")]
    Invalid(&'static str),
    #[error("unsupported required replay track {track}, schema {schema}, codec {codec}")]
    UnsupportedTrack { track: u32, schema: u32, codec: String },
    #[error("invalid magic header")]
    BadMagic,
    #[error("unsupported format version {0}")]
    UnsupportedVersion(u16),
    #[error("unexpected end of buffer")]
    UnexpectedEof,
    #[error("invalid utf-8 string")]
    InvalidUtf8,
    #[error("invalid tag value {0}")]
    InvalidTag(u8),
    #[error("invalid section voxel count {0}")]
    InvalidSectionLen(usize),
    #[error("gzip io error: {0}")]
    Io(#[from] std::io::Error),
}

/// One non-empty 16×16×16 subchunk section stored in paletted YZX order
/// (`idx = (y << 8) | (z << 4) | x`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArenaSection {
    /// Section Y coordinate (block Y = `sy * 16 .. sy * 16 + 16`; overworld `-4..=19`).
    pub sy: i8,
    /// Distinct `BlockState(u16)` values present in this section.
    pub palette: Vec<u16>,
    /// 4096 palette indices (empty when `palette.len() == 1`).
    pub indices: Vec<u16>,
}

impl ArenaSection {
    /// Build a compact paletted section from 4096 raw `BlockState` IDs in YZX order.
    /// Returns `None` if every block is air (`0`).
    pub fn from_voxels(sy: i8, voxels: &[u16; SECTION_VOXELS]) -> Option<Self> {
        let mut all_air = true;
        let first = voxels[0];
        let mut uniform = true;
        for &v in voxels {
            if v != 0 {
                all_air = false;
            }
            if v != first {
                uniform = false;
            }
        }
        if all_air {
            return None;
        }
        if uniform {
            return Some(Self {
                sy,
                palette: vec![first],
                indices: Vec::new(),
            });
        }
        let mut palette: Vec<u16> = Vec::with_capacity(16);
        let mut map: rustc_hash::FxHashMap<u16, u16> = rustc_hash::FxHashMap::default();
        let mut indices = Vec::with_capacity(SECTION_VOXELS);
        for &v in voxels {
            let idx = *map.entry(v).or_insert_with(|| {
                let id = palette.len() as u16;
                palette.push(v);
                id
            });
            indices.push(idx);
        }
        Some(Self {
            sy,
            palette,
            indices,
        })
    }

    /// Expand this section into 4096 `BlockState(u16)` IDs in YZX order.
    pub fn to_voxels(&self) -> [u16; SECTION_VOXELS] {
        if self.palette.is_empty() {
            return [0; SECTION_VOXELS];
        }
        if self.palette.len() == 1 {
            return [self.palette[0]; SECTION_VOXELS];
        }
        let mut out = [0u16; SECTION_VOXELS];
        for (dst, &pi) in out.iter_mut().zip(self.indices.iter()) {
            *dst = self.palette.get(pi as usize).copied().unwrap_or(0);
        }
        out
    }
}

/// One chunk's initial terrain snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArenaChunk {
    /// Logical world slot (see [`dimension`]); always `0` in v1..=v4.
    pub dim: u8,
    pub cx: i32,
    pub cz: i32,
    /// 4×4 surface biome IDs (`bz * 4 + bx`, each cell covers 4×4 blocks) for
    /// grass/foliage/water tinting.
    pub biomes_4x4: [u16; 16],
    pub sections: Vec<ArenaSection>,
}

/// Content-addressed snapshot of an arena cell's initial chunks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArenaSnapshot {
    pub mc_data_version: u32,
    pub origin_x: i32,
    pub origin_z: i32,
    pub min_cx: i32,
    pub max_cx: i32,
    pub min_cz: i32,
    pub max_cz: i32,
    pub chunks: Vec<ArenaChunk>,
}

impl ArenaSnapshot {
    pub fn encode_raw(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(self.chunks.len() * 4096);
        w.bytes(&BCARENA_MAGIC);
        w.u16(ARENA_VERSION);
        w.u32(self.mc_data_version);
        w.i32(self.origin_x);
        w.i32(self.origin_z);
        w.i32(self.min_cx);
        w.i32(self.max_cx);
        w.i32(self.min_cz);
        w.i32(self.max_cz);
        w.u32(self.chunks.len() as u32);
        for chunk in &self.chunks {
            w.u8(chunk.dim);
            w.i32(chunk.cx);
            w.i32(chunk.cz);
            for &b in &chunk.biomes_4x4 {
                w.u16(b);
            }
            w.u8(chunk.sections.len() as u8);
            for sec in &chunk.sections {
                w.i8(sec.sy);
                w.u16(sec.palette.len() as u16);
                for &st in &sec.palette {
                    w.u16(st);
                }
                match arena_bits_per_entry(sec.palette.len()) {
                    0 => {
                        // uniform section: 0 index bytes
                    }
                    1 => {
                        for chunk in sec.indices.chunks_exact(8) {
                            let mut byte = 0u8;
                            for (bit, &idx) in chunk.iter().enumerate() {
                                byte |= ((idx as u8) & 1) << bit;
                            }
                            w.u8(byte);
                        }
                    }
                    2 => {
                        for chunk in sec.indices.chunks_exact(4) {
                            let byte = ((chunk[0] as u8) & 3)
                                | (((chunk[1] as u8) & 3) << 2)
                                | (((chunk[2] as u8) & 3) << 4)
                                | (((chunk[3] as u8) & 3) << 6);
                            w.u8(byte);
                        }
                    }
                    4 => {
                        for pair in sec.indices.chunks_exact(2) {
                            let byte = ((pair[0] as u8) & 0x0F) | (((pair[1] as u8) & 0x0F) << 4);
                            w.u8(byte);
                        }
                    }
                    8 => {
                        for &idx in &sec.indices {
                            w.u8(idx as u8);
                        }
                    }
                    _ => {
                        for &idx in &sec.indices {
                            w.u16(idx);
                        }
                    }
                }
            }
        }
        w.into_inner()
    }

    pub fn decode_raw(data: &[u8]) -> Result<Self, ReplayError> {
        let mut r = Reader::new(data);
        let magic = r.fixed::<4>()?;
        if magic != BCARENA_MAGIC {
            return Err(ReplayError::BadMagic);
        }
        let ver = r.u16()?;
        if !(1..=ARENA_VERSION).contains(&ver) {
            return Err(ReplayError::UnsupportedVersion(ver));
        }
        let mc_data_version = r.u32()?;
        let origin_x = r.i32()?;
        let origin_z = r.i32()?;
        let min_cx = r.i32()?;
        let max_cx = r.i32()?;
        let min_cz = r.i32()?;
        let max_cz = r.i32()?;
        let chunk_count = r.count(41, 1_048_576)?;
        let mut chunks = Vec::with_capacity(chunk_count.min(16_384));
        // A one-bit wire palette expands sixteen-fold into u16 indices.
        // Bound expanded allocations independently of the gzip byte limit.
        let mut section_budget = 256 * 1024 * 1024usize;
        for _ in 0..chunk_count {
            let dim = if ver >= 5 { dimension::clamp(r.u8()?) } else { dimension::OVERWORLD };
            let cx = r.i32()?;
            let cz = r.i32()?;
            let mut biomes_4x4 = [0u16; 16];
            for b in &mut biomes_4x4 {
                *b = r.u16()?;
            }
            let sec_count = r.u8()? as usize;
            section_budget = section_budget.checked_sub(sec_count * size_of::<ArenaSection>())
                .ok_or(ReplayError::Invalid("arena section budget"))?;
            let mut sections = Vec::with_capacity(sec_count);
            for _ in 0..sec_count {
                let sy = r.i8()?;
                let pal_len = r.u16()? as usize;
                let index_len = if pal_len <= 1 { 0 } else { SECTION_VOXELS };
                section_budget = section_budget.checked_sub((pal_len + index_len) * size_of::<u16>())
                    .ok_or(ReplayError::Invalid("arena index budget"))?;
                let mut palette = Vec::with_capacity(pal_len);
                for _ in 0..pal_len {
                    palette.push(r.u16()?);
                }
                let indices = if pal_len <= 1 {
                    Vec::new()
                } else if ver >= 7 {
                    match arena_bits_per_entry(pal_len) {
                        0 => Vec::new(),
                        1 => {
                            let slice = r.slice(SECTION_VOXELS / 8)?;
                            let mut v = Vec::with_capacity(SECTION_VOXELS);
                            for &byte in slice {
                                for bit in 0..8 {
                                    v.push(((byte >> bit) & 1) as u16);
                                }
                            }
                            v
                        }
                        2 => {
                            let slice = r.slice(SECTION_VOXELS / 4)?;
                            let mut v = Vec::with_capacity(SECTION_VOXELS);
                            for &byte in slice {
                                v.push((byte & 3) as u16);
                                v.push(((byte >> 2) & 3) as u16);
                                v.push(((byte >> 4) & 3) as u16);
                                v.push(((byte >> 6) & 3) as u16);
                            }
                            v
                        }
                        4 => {
                            let slice = r.slice(SECTION_VOXELS / 2)?;
                            let mut v = Vec::with_capacity(SECTION_VOXELS);
                            for &byte in slice {
                                v.push((byte & 0x0F) as u16);
                                v.push(((byte >> 4) & 0x0F) as u16);
                            }
                            v
                        }
                        8 => {
                            let slice = r.slice(SECTION_VOXELS)?;
                            slice.iter().map(|&b| b as u16).collect()
                        }
                        _ => {
                            let mut v = Vec::with_capacity(SECTION_VOXELS);
                            for _ in 0..SECTION_VOXELS {
                                v.push(r.u16()?);
                            }
                            v
                        }
                    }
                } else if pal_len <= 256 {
                    let slice = r.slice(SECTION_VOXELS)?;
                    slice.iter().map(|&b| b as u16).collect()
                } else {
                    let mut v = Vec::with_capacity(SECTION_VOXELS);
                    for _ in 0..SECTION_VOXELS {
                        v.push(r.u16()?);
                    }
                    v
                };
                sections.push(ArenaSection {
                    sy,
                    palette,
                    indices,
                });
            }
            chunks.push(ArenaChunk {
                dim,
                cx,
                cz,
                biomes_4x4,
                sections,
            });
        }
        Ok(Self {
            mc_data_version,
            origin_x,
            origin_z,
            min_cx,
            max_cx,
            min_cz,
            max_cz,
            chunks,
        })
    }

    pub fn sha256(&self) -> [u8; 32] {
        let raw = self.encode_raw();
        let digest = Sha256::digest(&raw);
        let mut out = [0u8; 32];
        out.copy_from_slice(&digest);
        out
    }

    pub fn encode_gzip(&self) -> Result<Vec<u8>, ReplayError> {
        gzip_compress(&self.encode_raw())
    }

    pub fn decode_gzip(bytes: &[u8]) -> Result<Self, ReplayError> {
        if bytes.len() >= 4 && bytes[0..4] == BCARENA_MAGIC {
            return Self::decode_raw(bytes);
        }
        let raw = gzip_decompress(bytes)?;
        Self::decode_raw(&raw)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RosterEntry {
    pub slot: u16,
    pub uuid: [u8; 16],
    pub name: String,
    pub team_color_rgb: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayHeader {
    pub mc_data_version: u32,
    pub round_id: String,
    pub mode: String,
    pub started_at_ms: u64,
    pub duration_ticks: u32,
    pub origin_x: i32,
    pub origin_z: i32,
    pub half_size: u16,
    pub arena_sha256: [u8; 32],
    pub roster: Vec<RosterEntry>,
    /// Raw worldgen seeds for `[Overworld, Nether, End]` persisted in v7+
    /// (`[0, 0, 0]` when unavailable or decoded from v1..=v6).
    pub seeds: [i64; 3],
}

/// One bidirectional block mutation recorded directly from `World::set_block`
/// / `World::set_blocks`. Carrying both `old_state` and `new_state` enables
/// O(1) forward AND reverse timeline scrubbing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockDelta {
    pub tick: u32,
    /// Logical world slot (see [`dimension`]); always `0` in v1..=v4.
    pub dim: u8,
    pub x: i32,
    pub y: i16,
    pub z: i32,
    pub old_state: u16,
    pub new_state: u16,
}

/// One player pose snapshot (sampled at up to 20 Hz = every tick in v3+,
/// delta-compressed with change-only loadout encoding on the wire).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PoseSample {
    pub tick: u32,
    pub slot: u16,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub yaw: f32,
    pub pitch: f32,
    pub flags: u16,
    pub hp_half: u8,
    pub absorption: u8,
    pub held_item: u16,
    pub off_hand: u16,
    /// Equipped armor `[helmet, chestplate, leggings, boots]` (`mc-data` `Item(u16)` IDs; `0` = empty).
    pub armor: [u16; 4],
}

/// One 20 Hz transient PvP/PvE projectile / entity snapshot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProjectileSample {
    pub tick: u32,
    pub entity_id: u32,
    pub kind: u8,
    /// Logical world slot (see [`dimension`]); always `0` in v1..=v4.
    pub dim: u8,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub yaw: f32,
    pub pitch: f32,
}

/// One 10 Hz / 5 Hz living mob snapshot recorded during a PvE or UHC run (v4+).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MobSample {
    pub tick: u32,
    pub entity_id: u32,
    pub kind: u16,
    /// Logical world slot (see [`dimension`]); always `0` in v1..=v4.
    pub dim: u8,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub yaw: f32,
    pub hp_half: u8,
    pub max_hp_half: u8,
    pub flags: u8,
}

/// One named timeline milestone marker (e.g. gold mined, chest looted, boss killed) (v4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayMarker {
    pub tick: u32,
    pub kind: String,
    pub label: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ReplayEvent {
    Damage {
        tick: u32,
        victim: u16,
        attacker: u16, // u16::MAX = environment
        amount_tenths: u16,
        is_crit: bool,
        blocked: bool,
    },
    Death {
        tick: u32,
        victim: u16,
        killer: u16, // u16::MAX = environment
        dim: u8,
        x: f32,
        y: f32,
        z: f32,
    },
    Border {
        tick: u32,
        dim: u8,
        center_x: f32,
        center_z: f32,
        size: f32,
    },
    Swing {
        tick: u32,
        slot: u16,
        offhand: bool,
    },
}

/// One compact inventory slot snapshot (v6+).
/// `item_id == 0` represents an empty slot (`count == 0`, `meta_id == 0`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ItemSlot {
    /// `mc-data` numeric `Item(u16)` ID (`0` = empty).
    pub item_id: u16,
    /// Stack count (`0..=64`).
    pub count: u8,
    /// 1-based index into `ReplayFile::item_meta` (`0` = plain unenchanted item).
    pub meta_id: u16,
}

impl ItemSlot {
    pub const EMPTY: Self = Self {
        item_id: 0,
        count: 0,
        meta_id: 0,
    };

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.item_id == 0 || self.count == 0
    }
}

/// Deduplicated non-plain item metadata stored once per unique signature in v6+.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ItemMetaEntry {
    /// Optional custom item display name (e.g. `"Golden Head"`, `"Hyper Apple"`).
    pub custom_name: String,
    /// Compact enchantments / potion summary (e.g. `"Sharpness III, Unbreaking II"`).
    pub detail: String,
    /// Bit flags ([`item_meta_flags`]).
    pub flags: u8,
}

/// Bidirectional inventory slot mutation (v6+) enabling O(1) forward AND reverse
/// timeline scrubbing across all 41 survival slots per player.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvDelta {
    pub tick: u32,
    pub player_slot: u16,
    /// `0..=8` hotbar, `9..=35` main inventory, `36..=39` armor `[H, C, L, B]`, `40` offhand.
    pub inv_slot: u8,
    pub old_item: ItemSlot,
    pub new_item: ItemSlot,
}

/// Per-player compact HUD state tracked via bidirectional [`HudDelta`]s in v6+.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HudState {
    /// Selected hotbar index (`0..=8`).
    pub selected_hotbar: u8,
    /// Hunger / food level (`0..=20`).
    pub food: u8,
    /// Experience level (`0..=65535`).
    pub xp_level: u16,
}

/// Bidirectional HUD state change (v6+) emitted only when hotbar selection,
/// food level, or XP level actually changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HudDelta {
    pub tick: u32,
    pub player_slot: u16,
    pub old: HudState,
    pub new: HudState,
}

/// Complete match/run replay file (`.bcreplay`). May embed the [`ArenaSnapshot`]
/// directly for self-contained local playback, or leave `embedded_arena: None`
/// and reference a deduplicated `.bcarena` blob via `header.arena_sha256`.
#[derive(Clone, Debug, PartialEq)]
pub struct ReplayFile {
    pub header: ReplayHeader,
    pub deltas: Vec<BlockDelta>,
    pub poses: Vec<PoseSample>,
    pub events: Vec<ReplayEvent>,
    pub projectiles: Vec<ProjectileSample>,
    pub mobs: Vec<MobSample>,
    pub markers: Vec<ReplayMarker>,
    pub meta_json: String,
    pub embedded_arena: Option<ArenaSnapshot>,
    /// Deduplicated item metadata table referenced 1-based by `ItemSlot::meta_id` (v6+).
    pub item_meta: Vec<ItemMetaEntry>,
    /// Bidirectional per-player 41-slot inventory deltas (v6+).
    pub inv_deltas: Vec<InvDelta>,
    /// Bidirectional per-player hotbar-slot / hunger / XP deltas (v6+).
    pub hud_deltas: Vec<HudDelta>,
}

impl ReplayFile {
    pub fn encode_raw(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(64 * 1024);
        w.bytes(&BCREPLAY_MAGIC);
        w.u16(FORMAT_VERSION);
        w.u32(self.header.mc_data_version);
        w.str(&self.header.round_id);
        w.str(&self.header.mode);
        w.u64(self.header.started_at_ms);
        w.u32(self.header.duration_ticks);
        w.i32(self.header.origin_x);
        w.i32(self.header.origin_z);
        w.u16(self.header.half_size);
        w.bytes(&self.header.arena_sha256);

        // Roster
        w.u16(self.header.roster.len() as u16);
        for r in &self.header.roster {
            w.u16(r.slot);
            w.bytes(&r.uuid);
            w.str(&r.name);
            w.u32(r.team_color_rgb);
        }

        // Block deltas (delta-encoded tick + relative coords + v5 dim)
        w.u32(self.deltas.len() as u32);
        let mut prev_tick: u32 = 0;
        let ox = self.header.origin_x;
        let oz = self.header.origin_z;
        for d in &self.deltas {
            let dt = d.tick.saturating_sub(prev_tick);
            prev_tick = d.tick;
            w.varu32(dt);
            w.i16((d.x - ox).clamp(i16::MIN as i32, i16::MAX as i32) as i16);
            w.i16(d.y);
            w.i16((d.z - oz).clamp(i16::MIN as i32, i16::MAX as i32) as i16);
            w.u16(d.old_state);
            w.u16(d.new_state);
            w.u8(d.dim);
        }

        // Player poses (v3+: per-slot delta-packed 1/32 block pos + change-only loadout)
        w.u32(self.poses.len() as u32);
        prev_tick = 0;
        #[derive(Clone, Copy)]
        struct PrevPose {
            x: i32,
            y: i32,
            z: i32,
            yaw: u8,
            pitch: i8,
            flags: u16,
            hp: u8,
            abs: u8,
            held: u16,
            off: u16,
            armor: [u16; 4],
        }
        let mut prev_by_slot: rustc_hash::FxHashMap<u16, PrevPose> =
            rustc_hash::FxHashMap::default();
        for p in &self.poses {
            let dt = p.tick.saturating_sub(prev_tick);
            prev_tick = p.tick;
            w.varu32(dt);
            w.varu32(p.slot as u32);

            let x32 = ((p.x - ox as f32) * 32.0).round() as i32;
            let y32 = (p.y * 32.0).round() as i32;
            let z32 = ((p.z - oz as f32) * 32.0).round() as i32;
            let yaw_u8 = ((p.yaw.rem_euclid(360.0) / 360.0) * 256.0) as u8;
            let pitch_i8 = (p.pitch.clamp(-90.0, 90.0) / 90.0 * 127.0).round() as i8;

            let (mask, dx, dy, dz) = match prev_by_slot.get(&p.slot) {
                None => (0b111u8, x32, y32, z32),
                Some(prev) => {
                    let mut m = 0u8;
                    if x32 != prev.x || y32 != prev.y || z32 != prev.z {
                        m |= 1 << 0;
                    }
                    if yaw_u8 != prev.yaw
                        || pitch_i8 != prev.pitch
                        || p.flags != prev.flags
                        || p.hp_half != prev.hp
                        || p.absorption != prev.abs
                    {
                        m |= 1 << 1;
                    }
                    if p.held_item != prev.held || p.off_hand != prev.off || p.armor != prev.armor {
                        m |= 1 << 2;
                    }
                    (m, x32.wrapping_sub(prev.x), y32.wrapping_sub(prev.y), z32.wrapping_sub(prev.z))
                }
            };
            w.u8(mask);
            if (mask & 1) != 0 {
                w.vari32(dx);
                w.vari32(dy);
                w.vari32(dz);
            }
            if (mask & 2) != 0 {
                w.u8(yaw_u8);
                w.i8(pitch_i8);
                w.u16(p.flags);
                w.u8(p.hp_half);
                w.u8(p.absorption);
            }
            if (mask & 4) != 0 {
                w.u16(p.held_item);
                w.u16(p.off_hand);
                for &a in &p.armor {
                    w.u16(a);
                }
            }
            prev_by_slot.insert(
                p.slot,
                PrevPose {
                    x: x32,
                    y: y32,
                    z: z32,
                    yaw: yaw_u8,
                    pitch: pitch_i8,
                    flags: p.flags,
                    hp: p.hp_half,
                    abs: p.absorption,
                    held: p.held_item,
                    off: p.off_hand,
                    armor: p.armor,
                },
            );
        }

        // Discrete events
        w.u32(self.events.len() as u32);
        for ev in &self.events {
            match *ev {
                ReplayEvent::Damage {
                    tick,
                    victim,
                    attacker,
                    amount_tenths,
                    is_crit,
                    blocked,
                } => {
                    w.u8(1);
                    w.u32(tick);
                    w.u16(victim);
                    w.u16(attacker);
                    w.u16(amount_tenths);
                    let flags = (is_crit as u8) | ((blocked as u8) << 1);
                    w.u8(flags);
                }
                ReplayEvent::Death {
                    tick,
                    victim,
                    killer,
                    dim,
                    x,
                    y,
                    z,
                } => {
                    w.u8(2);
                    w.u32(tick);
                    w.u16(victim);
                    w.u16(killer);
                    w.f32(x);
                    w.f32(y);
                    w.f32(z);
                    w.u8(dim);
                }
                ReplayEvent::Border {
                    tick,
                    dim,
                    center_x,
                    center_z,
                    size,
                } => {
                    w.u8(3);
                    w.u32(tick);
                    w.f32(center_x);
                    w.f32(center_z);
                    w.f32(size);
                    w.u8(dim);
                }
                ReplayEvent::Swing {
                    tick,
                    slot,
                    offhand,
                } => {
                    w.u8(4);
                    w.u32(tick);
                    w.u16(slot);
                    w.u8(offhand as u8);
                }
            }
        }

        // 20 Hz transient projectiles (v3+, v5 carries dim)
        w.u32(self.projectiles.len() as u32);
        prev_tick = 0;
        let mut prev_proj: rustc_hash::FxHashMap<u32, (i32, i32, i32)> =
            rustc_hash::FxHashMap::default();
        for pr in &self.projectiles {
            let dt = pr.tick.saturating_sub(prev_tick);
            prev_tick = pr.tick;
            w.varu32(dt);
            w.varu32(pr.entity_id);
            w.u8(pr.kind);
            w.u8(pr.dim);
            let x32 = ((pr.x - ox as f32) * 32.0).round() as i32;
            let y32 = (pr.y * 32.0).round() as i32;
            let z32 = ((pr.z - oz as f32) * 32.0).round() as i32;
            let (dx, dy, dz) = match prev_proj.get(&pr.entity_id) {
                None => (x32, y32, z32),
                Some(&(px, py, pz)) => (x32.wrapping_sub(px), y32.wrapping_sub(py), z32.wrapping_sub(pz)),
            };
            prev_proj.insert(pr.entity_id, (x32, y32, z32));
            w.vari32(dx);
            w.vari32(dy);
            w.vari32(dz);
            w.u8(((pr.yaw.rem_euclid(360.0) / 360.0) * 256.0) as u8);
            w.i8((pr.pitch.clamp(-90.0, 90.0) / 90.0 * 127.0).round() as i8);
        }

        // 10 Hz / 5 Hz mobs (v4+, v5 carries dim in mask & 4)
        w.u32(self.mobs.len() as u32);
        prev_tick = 0;
        #[derive(Clone, Copy)]
        struct PrevMob {
            x: i32,
            y: i32,
            z: i32,
            yaw: u8,
            hp: u8,
            flags: u8,
            kind: u16,
            max_hp: u8,
            dim: u8,
        }
        let mut prev_mobs: rustc_hash::FxHashMap<u32, PrevMob> = rustc_hash::FxHashMap::default();
        for m in &self.mobs {
            let dt = m.tick.saturating_sub(prev_tick);
            prev_tick = m.tick;
            w.varu32(dt);
            w.varu32(m.entity_id);
            let x32 = ((m.x - ox as f32) * 32.0).round() as i32;
            let y32 = (m.y * 32.0).round() as i32;
            let z32 = ((m.z - oz as f32) * 32.0).round() as i32;
            let yaw_u8 = ((m.yaw.rem_euclid(360.0) / 360.0) * 256.0) as u8;
            let (mask, dx, dy, dz) = match prev_mobs.get(&m.entity_id) {
                None => (0b111u8, x32, y32, z32),
                Some(prev) => {
                    let mut mask = 0u8;
                    if x32 != prev.x || y32 != prev.y || z32 != prev.z {
                        mask |= 1 << 0;
                    }
                    if yaw_u8 != prev.yaw || m.hp_half != prev.hp || m.flags != prev.flags {
                        mask |= 1 << 1;
                    }
                    if m.kind != prev.kind || m.max_hp_half != prev.max_hp || m.dim != prev.dim {
                        mask |= 1 << 2;
                    }
                    (mask, x32.wrapping_sub(prev.x), y32.wrapping_sub(prev.y), z32.wrapping_sub(prev.z))
                }
            };
            w.u8(mask);
            if (mask & 1) != 0 {
                w.vari32(dx);
                w.vari32(dy);
                w.vari32(dz);
            }
            if (mask & 2) != 0 {
                w.u8(yaw_u8);
                w.u8(m.hp_half);
                w.u8(m.flags);
            }
            if (mask & 4) != 0 {
                w.u16(m.kind);
                w.u8(m.max_hp_half);
                w.u8(m.dim);
            }
            prev_mobs.insert(
                m.entity_id,
                PrevMob {
                    x: x32,
                    y: y32,
                    z: z32,
                    yaw: yaw_u8,
                    hp: m.hp_half,
                    flags: m.flags,
                    kind: m.kind,
                    max_hp: m.max_hp_half,
                    dim: m.dim,
                },
            );
        }

        // Milestone markers (v4)
        w.u32(self.markers.len() as u32);
        prev_tick = 0;
        for mk in &self.markers {
            let dt = mk.tick.saturating_sub(prev_tick);
            prev_tick = mk.tick;
            w.varu32(dt);
            w.str(&mk.kind);
            w.str(&mk.label);
        }

        // Structured metadata JSON (v4)
        let meta_bytes = self.meta_json.as_bytes();
        w.u32(meta_bytes.len() as u32);
        w.bytes(meta_bytes);

        // Optional embedded arena blob
        match &self.embedded_arena {
            Some(arena) => {
                let raw = arena.encode_raw();
                w.u8(1);
                w.u32(raw.len() as u32);
                w.bytes(&raw);
            }
            None => w.u8(0),
        }

        // v6: Deduplicated item metadata table
        w.u32(self.item_meta.len() as u32);
        for meta in &self.item_meta {
            w.str(&meta.custom_name);
            w.str(&meta.detail);
            w.u8(meta.flags);
        }

        // v6: Bidirectional 41-slot inventory deltas
        w.u32(self.inv_deltas.len() as u32);
        prev_tick = 0;
        for d in &self.inv_deltas {
            let dt = d.tick.saturating_sub(prev_tick);
            prev_tick = d.tick;
            w.varu32(dt);
            w.varu32(d.player_slot as u32);
            w.u8(d.inv_slot);
            write_item_slot(&mut w, d.old_item);
            write_item_slot(&mut w, d.new_item);
        }

        // v6: Bidirectional per-player HUD deltas (selected hotbar, food, xp_level)
        w.u32(self.hud_deltas.len() as u32);
        prev_tick = 0;
        for h in &self.hud_deltas {
            let dt = h.tick.saturating_sub(prev_tick);
            prev_tick = h.tick;
            w.varu32(dt);
            w.varu32(h.player_slot as u32);
            w.u8(h.old.selected_hotbar);
            w.u8(h.old.food);
            w.varu32(h.old.xp_level as u32);
            w.u8(h.new.selected_hotbar);
            w.u8(h.new.food);
            w.varu32(h.new.xp_level as u32);
        }

        // v7: Worldgen seeds [Overworld, Nether, End]
        for &seed in &self.header.seeds {
            w.i64(seed);
        }

        w.into_inner()
    }

    pub fn decode_raw(data: &[u8]) -> Result<Self, ReplayError> {
        let mut r = Reader::new(data);
        let magic = r.fixed::<4>()?;
        if magic != BCREPLAY_MAGIC {
            return Err(ReplayError::BadMagic);
        }
        let ver = r.u16()?;
        if ver == ARCHIVE_VERSION {
            return crate::v8::decode(data);
        }
        if !(1..=FORMAT_VERSION).contains(&ver) {
            return Err(ReplayError::UnsupportedVersion(ver));
        }
        let mc_data_version = r.u32()?;
        let round_id = r.str()?;
        let mode = r.str()?;
        let started_at_ms = r.u64()?;
        let duration_ticks = r.u32()?;
        let origin_x = r.i32()?;
        let origin_z = r.i32()?;
        let half_size = r.u16()?;
        let arena_sha256 = r.fixed::<32>()?;

        let roster_len = r.u16()? as usize;
        let mut roster = Vec::with_capacity(roster_len);
        for _ in 0..roster_len {
            let slot = r.u16()?;
            let uuid = r.fixed::<16>()?;
            let name = r.str()?;
            let team_color_rgb = r.u32()?;
            roster.push(RosterEntry {
                slot,
                uuid,
                name,
                team_color_rgb,
            });
        }

        let delta_len = r.count(11, crate::MAX_DELTAS)?;
        let mut deltas = Vec::with_capacity(delta_len.min(524_288));
        let mut tick: u32 = 0;
        for _ in 0..delta_len {
            tick = tick.saturating_add(r.varu32()?);
            let rx = r.i16()? as i32;
            let y = r.i16()?;
            let rz = r.i16()? as i32;
            let old_state = r.u16()?;
            let new_state = r.u16()?;
            let dim = if ver >= 5 { dimension::clamp(r.u8()?) } else { dimension::OVERWORLD };
            deltas.push(BlockDelta {
                tick,
                dim,
                x: origin_x.checked_add(rx).ok_or(ReplayError::Invalid("block x overflow"))?,
                y,
                z: origin_z.checked_add(rz).ok_or(ReplayError::Invalid("block z overflow"))?,
                old_state,
                new_state,
            });
        }

        let pose_len = r.count(3, crate::MAX_POSES)?;
        let mut poses = Vec::with_capacity(pose_len.min(4_194_304));
        tick = 0;
        if ver >= 3 {
            #[derive(Clone, Copy, Default)]
            struct DecPose {
                x: i32,
                y: i32,
                z: i32,
                yaw: f32,
                pitch: f32,
                flags: u16,
                hp: u8,
                abs: u8,
                held: u16,
                off: u16,
                armor: [u16; 4],
            }
            let mut prev_by_slot: rustc_hash::FxHashMap<u16, DecPose> =
                rustc_hash::FxHashMap::default();
            for _ in 0..pose_len {
                tick = tick.saturating_add(r.varu32()?);
                let slot = r.varu32()? as u16;
                let mask = r.u8()?;
                let st = prev_by_slot.entry(slot).or_default();
                if (mask & 1) != 0 {
                    st.x = st.x.wrapping_add(r.vari32()?);
                    st.y = st.y.wrapping_add(r.vari32()?);
                    st.z = st.z.wrapping_add(r.vari32()?);
                }
                if (mask & 2) != 0 {
                    st.yaw = (r.u8()? as f32 / 256.0) * 360.0;
                    st.pitch = (r.i8()? as f32 / 127.0) * 90.0;
                    st.flags = r.u16()?;
                    st.hp = r.u8()?;
                    st.abs = r.u8()?;
                }
                if (mask & 4) != 0 {
                    st.held = r.u16()?;
                    st.off = r.u16()?;
                    st.armor = [r.u16()?, r.u16()?, r.u16()?, r.u16()?];
                }
                poses.push(PoseSample {
                    tick,
                    slot,
                    x: origin_x as f32 + st.x as f32 / 32.0,
                    y: st.y as f32 / 32.0,
                    z: origin_z as f32 + st.z as f32 / 32.0,
                    yaw: st.yaw,
                    pitch: st.pitch,
                    flags: st.flags,
                    hp_half: st.hp,
                    absorption: st.abs,
                    held_item: st.held,
                    off_hand: st.off,
                    armor: st.armor,
                });
            }
        } else {
            for _ in 0..pose_len {
                tick = tick.saturating_add(r.varu32()?);
                let slot = r.u16()?;
                let rx = r.i32()? as f32 / 32.0;
                let y = r.i16()? as f32 / 32.0;
                let rz = r.i32()? as f32 / 32.0;
                let yaw = (r.u8()? as f32 / 256.0) * 360.0;
                let pitch = (r.i8()? as f32 / 127.0) * 90.0;
                let flags = r.u16()?;
                let hp_half = r.u8()?;
                let absorption = r.u8()?;
                let held_item = r.u16()?;
                let (off_hand, armor) = if ver >= 2 {
                    (r.u16()?, [r.u16()?, r.u16()?, r.u16()?, r.u16()?])
                } else {
                    (0, [0; 4])
                };
                poses.push(PoseSample {
                    tick,
                    slot,
                    x: origin_x as f32 + rx,
                    y,
                    z: origin_z as f32 + rz,
                    yaw,
                    pitch,
                    flags,
                    hp_half,
                    absorption,
                    held_item,
                    off_hand,
                    armor,
                });
            }
        }

        let event_len = r.count(8, crate::MAX_EVENTS)?;
        let mut events = Vec::with_capacity(event_len.min(262_144));
        for _ in 0..event_len {
            let tag = r.u8()?;
            match tag {
                1 => {
                    let tick = r.u32()?;
                    let victim = r.u16()?;
                    let attacker = r.u16()?;
                    let amount_tenths = r.u16()?;
                    let flags = r.u8()?;
                    events.push(ReplayEvent::Damage {
                        tick,
                        victim,
                        attacker,
                        amount_tenths,
                        is_crit: (flags & 1) != 0,
                        blocked: (flags & 2) != 0,
                    });
                }
                2 => {
                    let tick = r.u32()?;
                    let victim = r.u16()?;
                    let killer = r.u16()?;
                    let x = r.f32()?;
                    let y = r.f32()?;
                    let z = r.f32()?;
                    let dim = if ver >= 5 { dimension::clamp(r.u8()?) } else { dimension::OVERWORLD };
                    events.push(ReplayEvent::Death {
                        tick,
                        victim,
                        killer,
                        dim,
                        x,
                        y,
                        z,
                    });
                }
                3 => {
                    let tick = r.u32()?;
                    let center_x = r.f32()?;
                    let center_z = r.f32()?;
                    let size = r.f32()?;
                    let dim = if ver >= 5 { dimension::clamp(r.u8()?) } else { dimension::OVERWORLD };
                    events.push(ReplayEvent::Border {
                        tick,
                        dim,
                        center_x,
                        center_z,
                        size,
                    });
                }
                4 => {
                    let tick = r.u32()?;
                    let slot = r.u16()?;
                    let offhand = r.u8()? != 0;
                    events.push(ReplayEvent::Swing {
                        tick,
                        slot,
                        offhand,
                    });
                }
                other => return Err(ReplayError::InvalidTag(other)),
            }
        }

        let projectiles = if ver >= 3 {
            let proj_len = r.count(8, crate::MAX_PROJECTILES)?;
            let mut out = Vec::with_capacity(proj_len.min(524_288));
            let mut prev_proj: rustc_hash::FxHashMap<u32, (i32, i32, i32)> =
                rustc_hash::FxHashMap::default();
            tick = 0;
            for _ in 0..proj_len {
                tick = tick.saturating_add(r.varu32()?);
                let entity_id = r.varu32()?;
                let kind = r.u8()?;
                let dim = if ver >= 5 { dimension::clamp(r.u8()?) } else { dimension::OVERWORLD };
                let st = prev_proj.entry(entity_id).or_insert((0, 0, 0));
                st.0 = st.0.wrapping_add(r.vari32()?);
                st.1 = st.1.wrapping_add(r.vari32()?);
                st.2 = st.2.wrapping_add(r.vari32()?);
                let yaw = (r.u8()? as f32 / 256.0) * 360.0;
                let pitch = (r.i8()? as f32 / 127.0) * 90.0;
                out.push(ProjectileSample {
                    tick,
                    entity_id,
                    kind,
                    dim,
                    x: origin_x as f32 + st.0 as f32 / 32.0,
                    y: st.1 as f32 / 32.0,
                    z: origin_z as f32 + st.2 as f32 / 32.0,
                    yaw,
                    pitch,
                });
            }
            out
        } else {
            Vec::new()
        };

        let (mobs, markers, meta_json) = if ver >= 4 {
            let mob_len = r.count(3, crate::MAX_MOBS)?;
            let mut out_mobs = Vec::with_capacity(mob_len.min(524_288));
            #[derive(Clone, Copy, Default)]
            struct DecMob {
                x: i32,
                y: i32,
                z: i32,
                yaw: f32,
                hp: u8,
                flags: u8,
                kind: u16,
                max_hp: u8,
                dim: u8,
            }
            let mut prev_mobs: rustc_hash::FxHashMap<u32, DecMob> =
                rustc_hash::FxHashMap::default();
            tick = 0;
            for _ in 0..mob_len {
                tick = tick.saturating_add(r.varu32()?);
                let entity_id = r.varu32()?;
                let mask = r.u8()?;
                let st = prev_mobs.entry(entity_id).or_default();
                if (mask & 1) != 0 {
                    st.x = st.x.wrapping_add(r.vari32()?);
                    st.y = st.y.wrapping_add(r.vari32()?);
                    st.z = st.z.wrapping_add(r.vari32()?);
                }
                if (mask & 2) != 0 {
                    st.yaw = (r.u8()? as f32 / 256.0) * 360.0;
                    st.hp = r.u8()?;
                    st.flags = r.u8()?;
                }
                if (mask & 4) != 0 {
                    st.kind = r.u16()?;
                    st.max_hp = r.u8()?;
                    st.dim = if ver >= 5 { dimension::clamp(r.u8()?) } else { dimension::OVERWORLD };
                }
                out_mobs.push(MobSample {
                    tick,
                    entity_id,
                    kind: st.kind,
                    dim: st.dim,
                    x: origin_x as f32 + st.x as f32 / 32.0,
                    y: st.y as f32 / 32.0,
                    z: origin_z as f32 + st.z as f32 / 32.0,
                    yaw: st.yaw,
                    hp_half: st.hp,
                    max_hp_half: st.max_hp,
                    flags: st.flags,
                });
            }

            let mk_len = r.count(5, crate::v8::MARKER_LIMIT)?;
            let mut out_markers = Vec::with_capacity(mk_len.min(16_384));
            tick = 0;
            for _ in 0..mk_len {
                tick = tick.saturating_add(r.varu32()?);
                let kind = r.str()?;
                let label = r.str()?;
                out_markers.push(ReplayMarker { tick, kind, label });
            }

            let meta_len = r.u32()? as usize;
            let meta_slice = r.slice(meta_len)?;
            let meta_json = std::str::from_utf8(meta_slice)
                .map(str::to_owned)
                .map_err(|_| ReplayError::InvalidUtf8)?;
            (out_mobs, out_markers, meta_json)
        } else {
            (Vec::new(), Vec::new(), String::new())
        };

        let has_arena = r.u8()?;
        let embedded_arena = if has_arena != 0 {
            let len = r.u32()? as usize;
            let slice = r.slice(len)?;
            Some(ArenaSnapshot::decode_raw(slice)?)
        } else {
            None
        };

        let (item_meta, inv_deltas, hud_deltas) = if ver >= 6 {
            let meta_count = r.count(5, u16::MAX as usize)?;
            let mut out_meta = Vec::with_capacity(meta_count);
            for _ in 0..meta_count {
                let custom_name = r.str()?;
                let detail = r.str()?;
                let flags = r.u8()?;
                out_meta.push(ItemMetaEntry {
                    custom_name,
                    detail,
                    flags,
                });
            }

            let inv_len = r.count(5, crate::MAX_INV_DELTAS)?;
            let mut out_inv = Vec::with_capacity(inv_len.min(524_288));
            tick = 0;
            for _ in 0..inv_len {
                tick = tick.saturating_add(r.varu32()?);
                let player_slot = r.varu32()? as u16;
                let inv_slot = r.u8()?;
                let old_item = read_item_slot(&mut r)?;
                let new_item = read_item_slot(&mut r)?;
                out_inv.push(InvDelta {
                    tick,
                    player_slot,
                    inv_slot,
                    old_item,
                    new_item,
                });
            }

            let hud_len = r.count(8, crate::MAX_HUD_DELTAS)?;
            let mut out_hud = Vec::with_capacity(hud_len.min(262_144));
            tick = 0;
            for _ in 0..hud_len {
                tick = tick.saturating_add(r.varu32()?);
                let player_slot = r.varu32()? as u16;
                let old = HudState {
                    selected_hotbar: r.u8()?,
                    food: r.u8()?,
                    xp_level: r.varu32()? as u16,
                };
                let new = HudState {
                    selected_hotbar: r.u8()?,
                    food: r.u8()?,
                    xp_level: r.varu32()? as u16,
                };
                out_hud.push(HudDelta {
                    tick,
                    player_slot,
                    old,
                    new,
                });
            }
            (out_meta, out_inv, out_hud)
        } else {
            (Vec::new(), Vec::new(), Vec::new())
        };

        // v7: Worldgen seeds [Overworld, Nether, End]
        let seeds = if ver >= 7 {
            [r.i64()?, r.i64()?, r.i64()?]
        } else {
            [0i64; 3]
        };

        if ver == FORMAT_VERSION && r.pos != data.len() {
            return Err(ReplayError::Invalid("trailing bytes in replay"));
        }
        Ok(Self {
            header: ReplayHeader {
                mc_data_version,
                round_id,
                mode,
                started_at_ms,
                duration_ticks,
                origin_x,
                origin_z,
                half_size,
                arena_sha256,
                roster,
                seeds,
            },
            deltas,
            poses,
            events,
            projectiles,
            mobs,
            markers,
            meta_json,
            embedded_arena,
            item_meta,
            inv_deltas,
            hud_deltas,
        })
    }

    pub fn encode_gzip(&self) -> Result<Vec<u8>, ReplayError> {
        gzip_compress(&self.encode_raw())
    }

    pub fn decode_gzip(bytes: &[u8]) -> Result<Self, ReplayError> {
        if bytes.len() >= 4 && bytes[0..4] == BCREPLAY_MAGIC {
            return Self::decode_raw(bytes);
        }
        let raw = gzip_decompress(bytes)?;
        Self::decode_raw(&raw)
    }
}

fn write_item_slot(w: &mut Writer, slot: ItemSlot) {
    if slot.is_empty() {
        w.varu32(0);
    } else {
        w.varu32(slot.item_id as u32);
        w.u8(slot.count);
        w.varu32(slot.meta_id as u32);
    }
}

fn read_item_slot(r: &mut Reader<'_>) -> Result<ItemSlot, ReplayError> {
    let item_id = r.varu32()? as u16;
    if item_id == 0 {
        return Ok(ItemSlot::EMPTY);
    }
    let count = r.u8()?;
    let meta_id = r.varu32()? as u16;
    Ok(ItemSlot {
        item_id,
        count,
        meta_id,
    })
}

fn gzip_compress(raw: &[u8]) -> Result<Vec<u8>, ReplayError> {
    let mut enc = GzEncoder::new(Vec::with_capacity(raw.len() / 4), Compression::new(6));
    enc.write_all(raw)?;
    Ok(enc.finish()?)
}

/// Hard upper bound on decompressed `.bcreplay` / `.bcarena` payload bytes (128 MiB) to prevent gzip OOM bombs.
const MAX_REPLAY_DECOMPRESSED_BYTES: u64 = 128 * 1024 * 1024;

fn gzip_decompress(bytes: &[u8]) -> Result<Vec<u8>, ReplayError> {
    let mut dec = GzDecoder::new(bytes).take(MAX_REPLAY_DECOMPRESSED_BYTES + 1);
    let mut out = Vec::new();
    dec.read_to_end(&mut out)?;
    if out.len() as u64 > MAX_REPLAY_DECOMPRESSED_BYTES {
        return Err(ReplayError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "replayed gzip payload exceeds maximum decompressed size",
        )));
    }
    Ok(out)
}

struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }
    fn into_inner(self) -> Vec<u8> {
        self.buf
    }
    fn bytes(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }
    fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    fn i8(&mut self, v: i8) {
        self.buf.push(v as u8);
    }
    fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn i16(&mut self, v: i16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn varu32(&mut self, mut v: u32) {
        loop {
            let mut b = (v & 0x7F) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            self.buf.push(b);
            if v == 0 {
                break;
            }
        }
    }
    fn vari32(&mut self, v: i32) {
        let zz = ((v << 1) ^ (v >> 31)) as u32;
        self.varu32(zz);
    }
    fn str(&mut self, s: &str) {
        let bytes = s.as_bytes();
        let len = bytes.len().min(u16::MAX as usize);
        self.u16(len as u16);
        self.bytes(&bytes[..len]);
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    /// Check declared record counts against both the recorder budget and
    /// the remaining wire bytes *before* reserving decoded storage.
    fn count(&mut self, min_width: usize, max: usize) -> Result<usize, ReplayError> {
        let n = self.u32()? as usize;
        if n > max || n > (self.data.len() - self.pos) / min_width {
            return Err(ReplayError::Invalid("invalid record count"));
        }
        Ok(n)
    }
    fn slice(&mut self, len: usize) -> Result<&'a [u8], ReplayError> {
        let end = self.pos.checked_add(len).ok_or(ReplayError::UnexpectedEof)?;
        if end > self.data.len() {
            return Err(ReplayError::UnexpectedEof);
        }
        let s = &self.data[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    fn fixed<const N: usize>(&mut self) -> Result<[u8; N], ReplayError> {
        let s = self.slice(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(s);
        Ok(out)
    }
    fn u8(&mut self) -> Result<u8, ReplayError> {
        Ok(self.slice(1)?[0])
    }
    fn i8(&mut self) -> Result<i8, ReplayError> {
        Ok(self.u8()? as i8)
    }
    fn u16(&mut self) -> Result<u16, ReplayError> {
        Ok(u16::from_le_bytes(self.fixed::<2>()?))
    }
    fn i16(&mut self) -> Result<i16, ReplayError> {
        Ok(i16::from_le_bytes(self.fixed::<2>()?))
    }
    fn u32(&mut self) -> Result<u32, ReplayError> {
        Ok(u32::from_le_bytes(self.fixed::<4>()?))
    }
    fn i32(&mut self) -> Result<i32, ReplayError> {
        Ok(i32::from_le_bytes(self.fixed::<4>()?))
    }
    fn u64(&mut self) -> Result<u64, ReplayError> {
        Ok(u64::from_le_bytes(self.fixed::<8>()?))
    }
    fn i64(&mut self) -> Result<i64, ReplayError> {
        Ok(i64::from_le_bytes(self.fixed::<8>()?))
    }
    fn f32(&mut self) -> Result<f32, ReplayError> {
        Ok(f32::from_le_bytes(self.fixed::<4>()?))
    }
    fn varu32(&mut self) -> Result<u32, ReplayError> {
        let mut out: u32 = 0;
        let mut shift = 0u32;
        for _ in 0..5 {
            let b = self.u8()?;
            if shift == 28 && b > 0x0f {
                return Err(ReplayError::Invalid("varint overflow"));
            }
            out |= ((b & 0x7F) as u32) << shift;
            if (b & 0x80) == 0 {
                return Ok(out);
            }
            shift += 7;
        }
        Err(ReplayError::UnexpectedEof)
    }
    fn vari32(&mut self) -> Result<i32, ReplayError> {
        let zz = self.varu32()?;
        Ok(((zz >> 1) as i32) ^ -((zz & 1) as i32))
    }
    fn str(&mut self) -> Result<String, ReplayError> {
        let len = self.u16()? as usize;
        let s = self.slice(len)?;
        std::str::from_utf8(s)
            .map(str::to_owned)
            .map_err(|_| ReplayError::InvalidUtf8)
    }
}

#[cfg(test)]
mod boat_format_tests {
    use super::*;

    #[test]
    fn boat_kinds_and_flags_match_viewer_contract() {
        assert_eq!(mob_kind::from_boat_type_name("minecraft:oak_boat"), mob_kind::OAK_BOAT);
        assert_eq!(mob_kind::from_boat_type_name("bamboo_raft"), mob_kind::BAMBOO_RAFT);
        assert_eq!(
            mob_kind::from_boat_type_name("minecraft:cherry_chest_boat"),
            mob_kind::CHERRY_CHEST_BOAT
        );
        assert_eq!(
            mob_kind::from_boat_type_name("minecraft:bamboo_chest_raft"),
            mob_kind::BAMBOO_CHEST_RAFT
        );
        for k in mob_kind::OAK_BOAT..=mob_kind::POPLAR_CHEST_BOAT {
            assert!(mob_kind::is_boat(k));
        }
        assert!(!mob_kind::is_boat(mob_kind::PIGLIN));
        assert_eq!(pose_flags::RIDING, 1 << 12);
        assert_eq!(mob_flags::PADDLE_LEFT, 1 << 4);
        assert_eq!(mob_flags::PADDLE_RIGHT, 1 << 5);
    }
}
