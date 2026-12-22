//! BeichenBiomes' display metadata for the Minecraft 26.4 Overworld.
//!
//! Every variant maps 1:1 to a valid Minecraft 26.4 `minecraft:*` biome
//! registry identifier while remaining completely independent of Mojang assets.

use serde::{Deserialize, Serialize};

/// Broad biome grouping for Cubiomes-style filters, search presets, and stats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BiomeCategory {
    Ocean,
    River,
    Beach,
    Plains,
    Forest,
    Taiga,
    Jungle,
    Desert,
    Savanna,
    Swamp,
    Badlands,
    Mountain,
    Snowy,
    Mushroom,
    Cave,
}

impl BiomeCategory {
    pub const ALL: [BiomeCategory; 15] = [
        Self::Ocean,
        Self::River,
        Self::Beach,
        Self::Plains,
        Self::Forest,
        Self::Taiga,
        Self::Jungle,
        Self::Desert,
        Self::Savanna,
        Self::Swamp,
        Self::Badlands,
        Self::Mountain,
        Self::Snowy,
        Self::Mushroom,
        Self::Cave,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Ocean => "ocean",
            Self::River => "river",
            Self::Beach => "beach",
            Self::Plains => "plains",
            Self::Forest => "forest",
            Self::Taiga => "taiga",
            Self::Jungle => "jungle",
            Self::Desert => "desert",
            Self::Savanna => "savanna",
            Self::Swamp => "swamp",
            Self::Badlands => "badlands",
            Self::Mountain => "mountain",
            Self::Snowy => "snowy",
            Self::Mushroom => "mushroom",
            Self::Cave => "cave",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        let norm = s.trim().to_ascii_lowercase();
        let norm = norm.strip_prefix("category:").unwrap_or(&norm);
        match norm {
            "ocean" | "oceans" => Some(Self::Ocean),
            "river" | "rivers" => Some(Self::River),
            "beach" | "beaches" | "coast" => Some(Self::Beach),
            "plains" => Some(Self::Plains),
            "forest" | "forests" => Some(Self::Forest),
            "taiga" | "taigas" => Some(Self::Taiga),
            "jungle" | "jungles" => Some(Self::Jungle),
            "desert" | "deserts" => Some(Self::Desert),
            "savanna" | "savannas" => Some(Self::Savanna),
            "swamp" | "swamps" => Some(Self::Swamp),
            "badlands" | "mesa" => Some(Self::Badlands),
            "mountain" | "mountains" | "peaks" => Some(Self::Mountain),
            "snowy" | "snow" | "frozen" => Some(Self::Snowy),
            "mushroom" => Some(Self::Mushroom),
            "cave" | "caves" => Some(Self::Cave),
            _ => None,
        }
    }
}

/// Dense local display index. This is not a network biome ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum BiomeId {
    // Oceans & Coasts (0..=12)
    DeepFrozenOcean = 0,
    FrozenOcean = 1,
    DeepColdOcean = 2,
    ColdOcean = 3,
    DeepOcean = 4,
    Ocean = 5,
    DeepLukewarmOcean = 6,
    LukewarmOcean = 7,
    WarmOcean = 8,
    Beach = 9,
    SnowyBeach = 10,
    StonyShore = 11,
    MushroomFields = 12,

    // Rivers (13..=14)
    River = 13,
    FrozenRiver = 14,

    // Snowy / Frozen Land (15..=21)
    SnowyPlains = 15,
    IceSpikes = 16,
    SnowyTaiga = 17,
    Grove = 18,
    SnowySlopes = 19,
    FrozenPeaks = 20,
    JaggedPeaks = 21,

    // Cold / Boreal / Highlands (22..=28)
    Taiga = 22,
    OldGrowthPineTaiga = 23,
    OldGrowthSpruceTaiga = 24,
    WindsweptHills = 25,
    WindsweptGravellyHills = 26,
    WindsweptForest = 27,
    StonyPeaks = 28,

    // Temperate (29..=39)
    Plains = 29,
    SunflowerPlains = 30,
    Meadow = 31,
    CherryGrove = 32,
    Forest = 33,
    FlowerForest = 34,
    BirchForest = 35,
    OldGrowthBirchForest = 36,
    DarkForest = 37,
    PaleGarden = 38,
    Swamp = 39,

    // Warm / Arid / Tropical (40..=50)
    Savanna = 40,
    SavannaPlateau = 41,
    WindsweptSavanna = 42,
    Desert = 43,
    Badlands = 44,
    WoodedBadlands = 45,
    ErodedBadlands = 46,
    Jungle = 47,
    SparseJungle = 48,
    BambooJungle = 49,
    MangroveSwamp = 50,

    DappledForest = 51,

    // Underground
    DripstoneCaves = 52,
    LushCaves = 53,
    DeepDark = 54,
    IceCaves = 55,
    SulfurCaves = 56,
}

/// Number of surface biomes in the display palette.
pub const SURFACE_BIOME_COUNT: usize = BiomeId::DripstoneCaves as usize;
/// Number of Overworld biomes, including the underground ones.
pub const TOTAL_BIOME_COUNT: usize = BiomeId::SulfurCaves as usize + 1;

/// Every biome in ordinal order.
pub const ALL_BIOMES: [BiomeId; TOTAL_BIOME_COUNT] = [
    BiomeId::DeepFrozenOcean,
    BiomeId::FrozenOcean,
    BiomeId::DeepColdOcean,
    BiomeId::ColdOcean,
    BiomeId::DeepOcean,
    BiomeId::Ocean,
    BiomeId::DeepLukewarmOcean,
    BiomeId::LukewarmOcean,
    BiomeId::WarmOcean,
    BiomeId::Beach,
    BiomeId::SnowyBeach,
    BiomeId::StonyShore,
    BiomeId::MushroomFields,
    BiomeId::River,
    BiomeId::FrozenRiver,
    BiomeId::SnowyPlains,
    BiomeId::IceSpikes,
    BiomeId::SnowyTaiga,
    BiomeId::Grove,
    BiomeId::SnowySlopes,
    BiomeId::FrozenPeaks,
    BiomeId::JaggedPeaks,
    BiomeId::Taiga,
    BiomeId::OldGrowthPineTaiga,
    BiomeId::OldGrowthSpruceTaiga,
    BiomeId::WindsweptHills,
    BiomeId::WindsweptGravellyHills,
    BiomeId::WindsweptForest,
    BiomeId::StonyPeaks,
    BiomeId::Plains,
    BiomeId::SunflowerPlains,
    BiomeId::Meadow,
    BiomeId::CherryGrove,
    BiomeId::Forest,
    BiomeId::FlowerForest,
    BiomeId::BirchForest,
    BiomeId::OldGrowthBirchForest,
    BiomeId::DarkForest,
    BiomeId::PaleGarden,
    BiomeId::Swamp,
    BiomeId::Savanna,
    BiomeId::SavannaPlateau,
    BiomeId::WindsweptSavanna,
    BiomeId::Desert,
    BiomeId::Badlands,
    BiomeId::WoodedBadlands,
    BiomeId::ErodedBadlands,
    BiomeId::Jungle,
    BiomeId::SparseJungle,
    BiomeId::BambooJungle,
    BiomeId::MangroveSwamp,
    BiomeId::DappledForest,
    BiomeId::DripstoneCaves,
    BiomeId::LushCaves,
    BiomeId::DeepDark,
    BiomeId::IceCaves,
    BiomeId::SulfurCaves,
];

impl BiomeId {
    #[inline(always)]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[inline(always)]
    pub const fn from_index(idx: usize) -> Option<Self> {
        if idx < TOTAL_BIOME_COUNT {
            Some(ALL_BIOMES[idx])
        } else {
            None
        }
    }

    /// Exact Minecraft 26.4 registry identifier (`minecraft:*`).
    pub const fn minecraft_id(self) -> &'static str {
        match self {
            Self::DeepFrozenOcean => "minecraft:deep_frozen_ocean",
            Self::FrozenOcean => "minecraft:frozen_ocean",
            Self::DeepColdOcean => "minecraft:deep_cold_ocean",
            Self::ColdOcean => "minecraft:cold_ocean",
            Self::DeepOcean => "minecraft:deep_ocean",
            Self::Ocean => "minecraft:ocean",
            Self::DeepLukewarmOcean => "minecraft:deep_lukewarm_ocean",
            Self::LukewarmOcean => "minecraft:lukewarm_ocean",
            Self::WarmOcean => "minecraft:warm_ocean",
            Self::Beach => "minecraft:beach",
            Self::SnowyBeach => "minecraft:snowy_beach",
            Self::StonyShore => "minecraft:stony_shore",
            Self::MushroomFields => "minecraft:mushroom_fields",
            Self::River => "minecraft:river",
            Self::FrozenRiver => "minecraft:frozen_river",
            Self::SnowyPlains => "minecraft:snowy_plains",
            Self::IceSpikes => "minecraft:ice_spikes",
            Self::SnowyTaiga => "minecraft:snowy_taiga",
            Self::Grove => "minecraft:grove",
            Self::SnowySlopes => "minecraft:snowy_slopes",
            Self::FrozenPeaks => "minecraft:frozen_peaks",
            Self::JaggedPeaks => "minecraft:jagged_peaks",
            Self::Taiga => "minecraft:taiga",
            Self::OldGrowthPineTaiga => "minecraft:old_growth_pine_taiga",
            Self::OldGrowthSpruceTaiga => "minecraft:old_growth_spruce_taiga",
            Self::WindsweptHills => "minecraft:windswept_hills",
            Self::WindsweptGravellyHills => "minecraft:windswept_gravelly_hills",
            Self::WindsweptForest => "minecraft:windswept_forest",
            Self::StonyPeaks => "minecraft:stony_peaks",
            Self::Plains => "minecraft:plains",
            Self::SunflowerPlains => "minecraft:sunflower_plains",
            Self::Meadow => "minecraft:meadow",
            Self::CherryGrove => "minecraft:cherry_grove",
            Self::Forest => "minecraft:forest",
            Self::FlowerForest => "minecraft:flower_forest",
            Self::BirchForest => "minecraft:birch_forest",
            Self::OldGrowthBirchForest => "minecraft:old_growth_birch_forest",
            Self::DarkForest => "minecraft:dark_forest",
            Self::PaleGarden => "minecraft:pale_garden",
            Self::Swamp => "minecraft:swamp",
            Self::Savanna => "minecraft:savanna",
            Self::SavannaPlateau => "minecraft:savanna_plateau",
            Self::WindsweptSavanna => "minecraft:windswept_savanna",
            Self::Desert => "minecraft:desert",
            Self::Badlands => "minecraft:badlands",
            Self::WoodedBadlands => "minecraft:wooded_badlands",
            Self::ErodedBadlands => "minecraft:eroded_badlands",
            Self::Jungle => "minecraft:jungle",
            Self::SparseJungle => "minecraft:sparse_jungle",
            Self::BambooJungle => "minecraft:bamboo_jungle",
            Self::MangroveSwamp => "minecraft:mangrove_swamp",
            Self::DripstoneCaves => "minecraft:dripstone_caves",
            Self::LushCaves => "minecraft:lush_caves",
            Self::DeepDark => "minecraft:deep_dark",
            Self::DappledForest => "minecraft:dappled_forest",
            Self::IceCaves => "minecraft:ice_caves",
            Self::SulfurCaves => "minecraft:sulfur_caves",
        }
    }

    /// Short snake_case name without the `minecraft:` prefix.
    pub const fn short_name(self) -> &'static str {
        match self {
            Self::DeepFrozenOcean => "deep_frozen_ocean",
            Self::FrozenOcean => "frozen_ocean",
            Self::DeepColdOcean => "deep_cold_ocean",
            Self::ColdOcean => "cold_ocean",
            Self::DeepOcean => "deep_ocean",
            Self::Ocean => "ocean",
            Self::DeepLukewarmOcean => "deep_lukewarm_ocean",
            Self::LukewarmOcean => "lukewarm_ocean",
            Self::WarmOcean => "warm_ocean",
            Self::Beach => "beach",
            Self::SnowyBeach => "snowy_beach",
            Self::StonyShore => "stony_shore",
            Self::MushroomFields => "mushroom_fields",
            Self::River => "river",
            Self::FrozenRiver => "frozen_river",
            Self::SnowyPlains => "snowy_plains",
            Self::IceSpikes => "ice_spikes",
            Self::SnowyTaiga => "snowy_taiga",
            Self::Grove => "grove",
            Self::SnowySlopes => "snowy_slopes",
            Self::FrozenPeaks => "frozen_peaks",
            Self::JaggedPeaks => "jagged_peaks",
            Self::Taiga => "taiga",
            Self::OldGrowthPineTaiga => "old_growth_pine_taiga",
            Self::OldGrowthSpruceTaiga => "old_growth_spruce_taiga",
            Self::WindsweptHills => "windswept_hills",
            Self::WindsweptGravellyHills => "windswept_gravelly_hills",
            Self::WindsweptForest => "windswept_forest",
            Self::StonyPeaks => "stony_peaks",
            Self::Plains => "plains",
            Self::SunflowerPlains => "sunflower_plains",
            Self::Meadow => "meadow",
            Self::CherryGrove => "cherry_grove",
            Self::Forest => "forest",
            Self::FlowerForest => "flower_forest",
            Self::BirchForest => "birch_forest",
            Self::OldGrowthBirchForest => "old_growth_birch_forest",
            Self::DarkForest => "dark_forest",
            Self::PaleGarden => "pale_garden",
            Self::Swamp => "swamp",
            Self::Savanna => "savanna",
            Self::SavannaPlateau => "savanna_plateau",
            Self::WindsweptSavanna => "windswept_savanna",
            Self::Desert => "desert",
            Self::Badlands => "badlands",
            Self::WoodedBadlands => "wooded_badlands",
            Self::ErodedBadlands => "eroded_badlands",
            Self::Jungle => "jungle",
            Self::SparseJungle => "sparse_jungle",
            Self::BambooJungle => "bamboo_jungle",
            Self::MangroveSwamp => "mangrove_swamp",
            Self::DripstoneCaves => "dripstone_caves",
            Self::LushCaves => "lush_caves",
            Self::DeepDark => "deep_dark",
            Self::DappledForest => "dappled_forest",
            Self::IceCaves => "ice_caves",
            Self::SulfurCaves => "sulfur_caves",
        }
    }

    /// Human-readable display label.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::DeepFrozenOcean => "Deep Frozen Ocean",
            Self::FrozenOcean => "Frozen Ocean",
            Self::DeepColdOcean => "Deep Cold Ocean",
            Self::ColdOcean => "Cold Ocean",
            Self::DeepOcean => "Deep Ocean",
            Self::Ocean => "Ocean",
            Self::DeepLukewarmOcean => "Deep Lukewarm Ocean",
            Self::LukewarmOcean => "Lukewarm Ocean",
            Self::WarmOcean => "Warm Ocean",
            Self::Beach => "Beach",
            Self::SnowyBeach => "Snowy Beach",
            Self::StonyShore => "Stony Shore",
            Self::MushroomFields => "Mushroom Fields",
            Self::River => "River",
            Self::FrozenRiver => "Frozen River",
            Self::SnowyPlains => "Snowy Plains",
            Self::IceSpikes => "Ice Spikes",
            Self::SnowyTaiga => "Snowy Taiga",
            Self::Grove => "Grove",
            Self::SnowySlopes => "Snowy Slopes",
            Self::FrozenPeaks => "Frozen Peaks",
            Self::JaggedPeaks => "Jagged Peaks",
            Self::Taiga => "Taiga",
            Self::OldGrowthPineTaiga => "Old Growth Pine Taiga",
            Self::OldGrowthSpruceTaiga => "Old Growth Spruce Taiga",
            Self::WindsweptHills => "Windswept Hills",
            Self::WindsweptGravellyHills => "Windswept Gravelly Hills",
            Self::WindsweptForest => "Windswept Forest",
            Self::StonyPeaks => "Stony Peaks",
            Self::Plains => "Plains",
            Self::SunflowerPlains => "Sunflower Plains",
            Self::Meadow => "Meadow",
            Self::CherryGrove => "Cherry Grove",
            Self::Forest => "Forest",
            Self::FlowerForest => "Flower Forest",
            Self::BirchForest => "Birch Forest",
            Self::OldGrowthBirchForest => "Old Growth Birch Forest",
            Self::DarkForest => "Dark Forest",
            Self::PaleGarden => "Pale Garden",
            Self::Swamp => "Swamp",
            Self::Savanna => "Savanna",
            Self::SavannaPlateau => "Savanna Plateau",
            Self::WindsweptSavanna => "Windswept Savanna",
            Self::Desert => "Desert",
            Self::Badlands => "Badlands",
            Self::WoodedBadlands => "Wooded Badlands",
            Self::ErodedBadlands => "Eroded Badlands",
            Self::Jungle => "Jungle",
            Self::SparseJungle => "Sparse Jungle",
            Self::BambooJungle => "Bamboo Jungle",
            Self::MangroveSwamp => "Mangrove Swamp",
            Self::DripstoneCaves => "Dripstone Caves",
            Self::LushCaves => "Lush Caves",
            Self::DeepDark => "Deep Dark",
            Self::DappledForest => "Dappled Forest",
            Self::IceCaves => "Ice Caves",
            Self::SulfurCaves => "Sulfur Caves",
        }
    }

    /// Classic high-contrast seed-map RGB color palette.
    #[inline(always)]
    pub const fn color_rgb(self) -> [u8; 3] {
        match self {
            Self::DeepFrozenOcean => [64, 64, 144],
            Self::FrozenOcean => [112, 112, 214],
            Self::DeepColdOcean => [32, 32, 112],
            Self::ColdOcean => [32, 32, 168],
            Self::DeepOcean => [0, 0, 72],
            Self::Ocean => [0, 0, 128],
            Self::DeepLukewarmOcean => [0, 0, 96],
            Self::LukewarmOcean => [0, 28, 168],
            Self::WarmOcean => [0, 108, 184],
            Self::Beach => [250, 222, 85],
            Self::SnowyBeach => [250, 240, 192],
            Self::StonyShore => [162, 162, 132],
            Self::MushroomFields => [255, 0, 255],
            Self::River => [0, 64, 214],
            Self::FrozenRiver => [160, 160, 255],
            Self::SnowyPlains => [242, 246, 252],
            Self::IceSpikes => [180, 220, 228],
            Self::SnowyTaiga => [49, 85, 74],
            Self::Grove => [198, 226, 222],
            Self::SnowySlopes => [216, 234, 240],
            Self::FrozenPeaks => [234, 248, 255],
            Self::JaggedPeaks => [216, 220, 226],
            Self::Taiga => [11, 102, 89],
            Self::OldGrowthPineTaiga => [89, 102, 81],
            Self::OldGrowthSpruceTaiga => [129, 142, 121],
            Self::WindsweptHills => [96, 102, 96],
            Self::WindsweptGravellyHills => [136, 136, 136],
            Self::WindsweptForest => [80, 112, 80],
            Self::StonyPeaks => [186, 188, 192],
            Self::Plains => [141, 179, 96],
            Self::SunflowerPlains => [181, 219, 136],
            Self::Meadow => [140, 164, 112],
            Self::CherryGrove => [247, 185, 206],
            Self::Forest => [5, 102, 33],
            Self::FlowerForest => [45, 142, 73],
            Self::BirchForest => [48, 116, 68],
            Self::OldGrowthBirchForest => [88, 156, 108],
            Self::DarkForest => [64, 81, 26],
            Self::PaleGarden => [102, 106, 102],
            Self::Swamp => [7, 132, 108],
            Self::Savanna => [189, 178, 95],
            Self::SavannaPlateau => [167, 157, 100],
            Self::WindsweptSavanna => [229, 218, 135],
            Self::Desert => [250, 148, 24],
            Self::Badlands => [217, 69, 21],
            Self::WoodedBadlands => [176, 151, 101],
            Self::ErodedBadlands => [255, 109, 61],
            Self::Jungle => [83, 123, 9],
            Self::SparseJungle => [98, 139, 23],
            Self::BambooJungle => [118, 142, 20],
            Self::MangroveSwamp => [36, 112, 84],
            Self::DripstoneCaves => [193, 165, 143],
            Self::LushCaves => [155, 199, 67],
            Self::DeepDark => [14, 37, 42],
            Self::DappledForest => [122, 158, 66],
            Self::IceCaves => [91, 183, 234],
            Self::SulfurCaves => [218, 202, 68],
        }
    }

    #[inline(always)]
    pub const fn category(self) -> BiomeCategory {
        match self {
            Self::DeepFrozenOcean
            | Self::FrozenOcean
            | Self::DeepColdOcean
            | Self::ColdOcean
            | Self::DeepOcean
            | Self::Ocean
            | Self::DeepLukewarmOcean
            | Self::LukewarmOcean
            | Self::WarmOcean => BiomeCategory::Ocean,
            Self::River | Self::FrozenRiver => BiomeCategory::River,
            Self::Beach | Self::SnowyBeach | Self::StonyShore => BiomeCategory::Beach,
            Self::MushroomFields => BiomeCategory::Mushroom,
            Self::SnowyPlains | Self::IceSpikes | Self::SnowyTaiga | Self::Grove => {
                BiomeCategory::Snowy
            }
            Self::SnowySlopes
            | Self::FrozenPeaks
            | Self::JaggedPeaks
            | Self::StonyPeaks
            | Self::WindsweptHills
            | Self::WindsweptGravellyHills
            | Self::WindsweptForest => BiomeCategory::Mountain,
            Self::Taiga | Self::OldGrowthPineTaiga | Self::OldGrowthSpruceTaiga => {
                BiomeCategory::Taiga
            }
            Self::Plains | Self::SunflowerPlains | Self::Meadow => BiomeCategory::Plains,
            Self::Forest
            | Self::FlowerForest
            | Self::BirchForest
            | Self::OldGrowthBirchForest
            | Self::DarkForest
            | Self::DappledForest
            | Self::PaleGarden
            | Self::CherryGrove => BiomeCategory::Forest,
            Self::Swamp | Self::MangroveSwamp => BiomeCategory::Swamp,
            Self::Savanna | Self::SavannaPlateau | Self::WindsweptSavanna => BiomeCategory::Savanna,
            Self::Desert => BiomeCategory::Desert,
            Self::Badlands | Self::WoodedBadlands | Self::ErodedBadlands => BiomeCategory::Badlands,
            Self::Jungle | Self::SparseJungle | Self::BambooJungle => BiomeCategory::Jungle,
            Self::DripstoneCaves
            | Self::LushCaves
            | Self::DeepDark
            | Self::IceCaves
            | Self::SulfurCaves => BiomeCategory::Cave,
        }
    }

    #[inline(always)]
    pub const fn is_ocean(self) -> bool {
        matches!(self.category(), BiomeCategory::Ocean)
    }

    #[inline(always)]
    pub const fn is_deep_ocean(self) -> bool {
        matches!(
            self,
            Self::DeepFrozenOcean | Self::DeepColdOcean | Self::DeepOcean | Self::DeepLukewarmOcean
        )
    }

    #[inline(always)]
    pub const fn is_river(self) -> bool {
        matches!(self, Self::River | Self::FrozenRiver)
    }

    #[inline(always)]
    pub const fn is_water(self) -> bool {
        self.is_ocean() || self.is_river()
    }

    #[inline(always)]
    pub const fn is_snowy(self) -> bool {
        matches!(
            self,
            Self::DeepFrozenOcean
                | Self::FrozenOcean
                | Self::SnowyBeach
                | Self::FrozenRiver
                | Self::SnowyPlains
                | Self::IceSpikes
                | Self::IceCaves
                | Self::SnowyTaiga
                | Self::Grove
                | Self::SnowySlopes
                | Self::FrozenPeaks
                | Self::JaggedPeaks
        )
    }

    #[inline(always)]
    pub const fn is_mountain(self) -> bool {
        matches!(self.category(), BiomeCategory::Mountain)
    }

    /// True for dry, traversable surface biomes desirable around `(0, 0)` spawn.
    #[inline(always)]
    pub const fn is_playable_land(self) -> bool {
        !self.is_water()
            && !matches!(
                self.category(),
                BiomeCategory::Mushroom | BiomeCategory::Cave
            )
    }

    /// Parse a biome by short name (`"plains"`), namespaced name (`"minecraft:plains"`),
    /// or display name (`"Dark Forest"`).
    pub fn from_name(s: &str) -> Option<Self> {
        let norm = s
            .trim()
            .to_ascii_lowercase()
            .replace(' ', "_")
            .replace('-', "_");
        let stripped = norm.strip_prefix("minecraft:").unwrap_or(&norm);
        // Helpful common aliases.
        let alias = match stripped {
            "roofed_forest" => "dark_forest",
            "mesa" => "badlands",
            "extreme_hills" => "windswept_hills",
            "mega_taiga" => "old_growth_pine_taiga",
            "cherry" => "cherry_grove",
            "savannah" => "savanna",
            other => other,
        };
        ALL_BIOMES.iter().copied().find(|b| b.short_name() == alias)
    }
}
