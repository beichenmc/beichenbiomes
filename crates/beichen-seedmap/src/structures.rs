//! Overworld structure types and placement records shared by the seed finder,
//! map renderer, CLI, and GUI viewer.

use serde::{Deserialize, Serialize};

use crate::biome::BiomeId;

/// Overworld structure types placed by vanilla world generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum StructureKind {
    Village = 0,
    RuinedPortal = 1,
    DesertPyramid = 2,
    JungleTemple = 3,
    SwampHut = 4,
    Igloo = 5,
    PillagerOutpost = 6,
    OceanMonument = 7,
    Shipwreck = 8,
    BuriedTreasure = 9,
    WoodlandMansion = 10,
    AncientCity = 11,
    TrialChambers = 12,
    Stronghold = 13,
}

pub const ALL_STRUCTURES: [StructureKind; 14] = [
    StructureKind::Village,
    StructureKind::RuinedPortal,
    StructureKind::DesertPyramid,
    StructureKind::JungleTemple,
    StructureKind::SwampHut,
    StructureKind::Igloo,
    StructureKind::PillagerOutpost,
    StructureKind::OceanMonument,
    StructureKind::Shipwreck,
    StructureKind::BuriedTreasure,
    StructureKind::WoodlandMansion,
    StructureKind::AncientCity,
    StructureKind::TrialChambers,
    StructureKind::Stronghold,
];

/// Bitmask over [`StructureKind`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructureMask(pub u32);

impl StructureMask {
    pub const ALL: Self = Self((1u32 << 14) - 1);
    pub const NONE: Self = Self(0);

    #[inline(always)]
    pub const fn bit(kind: StructureKind) -> Self {
        Self(1u32 << (kind as u32))
    }

    #[inline(always)]
    pub const fn contains(self, kind: StructureKind) -> bool {
        (self.0 & (1u32 << (kind as u32))) != 0
    }

    #[inline(always)]
    pub const fn with(self, kind: StructureKind) -> Self {
        Self(self.0 | (1u32 << (kind as u32)))
    }

    #[inline(always)]
    pub const fn without(self, kind: StructureKind) -> Self {
        Self(self.0 & !(1u32 << (kind as u32)))
    }
}

impl Default for StructureMask {
    fn default() -> Self {
        Self::ALL
    }
}

impl StructureKind {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Village => "village",
            Self::RuinedPortal => "ruined_portal",
            Self::DesertPyramid => "desert_pyramid",
            Self::JungleTemple => "jungle_temple",
            Self::SwampHut => "swamp_hut",
            Self::Igloo => "igloo",
            Self::PillagerOutpost => "pillager_outpost",
            Self::OceanMonument => "ocean_monument",
            Self::Shipwreck => "shipwreck",
            Self::BuriedTreasure => "buried_treasure",
            Self::WoodlandMansion => "woodland_mansion",
            Self::AncientCity => "ancient_city",
            Self::TrialChambers => "trial_chambers",
            Self::Stronghold => "stronghold",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Village => "Village",
            Self::RuinedPortal => "Ruined Portal",
            Self::DesertPyramid => "Desert Pyramid",
            Self::JungleTemple => "Jungle Temple",
            Self::SwampHut => "Swamp Hut",
            Self::Igloo => "Igloo",
            Self::PillagerOutpost => "Pillager Outpost",
            Self::OceanMonument => "Ocean Monument",
            Self::Shipwreck => "Shipwreck",
            Self::BuriedTreasure => "Buried Treasure",
            Self::WoodlandMansion => "Woodland Mansion",
            Self::AncientCity => "Ancient City",
            Self::TrialChambers => "Trial Chambers",
            Self::Stronghold => "Stronghold",
        }
    }

    pub const fn minecraft_id(self) -> &'static str {
        match self {
            Self::Village => "minecraft:village_plains",
            Self::RuinedPortal => "minecraft:ruined_portal",
            Self::DesertPyramid => "minecraft:desert_pyramid",
            Self::JungleTemple => "minecraft:jungle_pyramid",
            Self::SwampHut => "minecraft:swamp_hut",
            Self::Igloo => "minecraft:igloo",
            Self::PillagerOutpost => "minecraft:pillager_outpost",
            Self::OceanMonument => "minecraft:monument",
            Self::Shipwreck => "minecraft:shipwreck",
            Self::BuriedTreasure => "minecraft:buried_treasure",
            Self::WoodlandMansion => "minecraft:mansion",
            Self::AncientCity => "minecraft:ancient_city",
            Self::TrialChambers => "minecraft:trial_chambers",
            Self::Stronghold => "minecraft:stronghold",
        }
    }

    /// Short 1–2 letter badge for compact map pins.
    pub const fn glyph(self) -> &'static str {
        match self {
            Self::Village => "V",
            Self::RuinedPortal => "P",
            Self::DesertPyramid => "D",
            Self::JungleTemple => "J",
            Self::SwampHut => "W",
            Self::Igloo => "I",
            Self::PillagerOutpost => "O",
            Self::OceanMonument => "M",
            Self::Shipwreck => "S",
            Self::BuriedTreasure => "X",
            Self::WoodlandMansion => "WM",
            Self::AncientCity => "AC",
            Self::TrialChambers => "TC",
            Self::Stronghold => "SH",
        }
    }

    /// Distinct marker RGB color for the seed map viewer & PNG renderer.
    pub const fn color_rgb(self) -> [u8; 3] {
        match self {
            Self::Village => [244, 212, 86],
            Self::RuinedPortal => [172, 74, 238],
            Self::DesertPyramid => [248, 178, 66],
            Self::JungleTemple => [92, 204, 88],
            Self::SwampHut => [82, 186, 148],
            Self::Igloo => [216, 244, 255],
            Self::PillagerOutpost => [170, 128, 102],
            Self::OceanMonument => [64, 214, 204],
            Self::Shipwreck => [180, 140, 92],
            Self::BuriedTreasure => [255, 74, 74],
            Self::WoodlandMansion => [138, 86, 52],
            Self::AncientCity => [36, 168, 186],
            Self::TrialChambers => [226, 122, 64],
            Self::Stronghold => [255, 96, 212],
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        let norm = s
            .trim()
            .to_ascii_lowercase()
            .replace(' ', "_")
            .replace('-', "_");
        let stripped = norm.strip_prefix("minecraft:").unwrap_or(&norm);
        let stripped = if stripped.starts_with("village") {
            "village"
        } else if stripped == "monument" {
            "ocean_monument"
        } else if stripped == "mansion" {
            "woodland_mansion"
        } else if stripped == "jungle_pyramid" {
            "jungle_temple"
        } else {
            stripped
        };
        ALL_STRUCTURES
            .iter()
            .copied()
            .find(|k| k.name() == stripped)
    }
}

/// One resolved structure location in world block coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructurePlacement {
    pub kind: StructureKind,
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub chunk_x: i32,
    pub chunk_z: i32,
    pub biome: BiomeId,
    /// Deterministic per-instance seed (for layout/rotation/loot).
    pub instance_seed: u64,
}
