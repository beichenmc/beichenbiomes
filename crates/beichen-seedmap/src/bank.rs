//! Curated border-aware UHC Seed Bank filters, auto-tagger, scorer, and generic HTTP/OAuth client.
//!
//! Completely self-contained and MIT-clean: contains no hardcoded server URLs or private credentials.
//! Users configure any Seed Bank server URL at runtime (CLI `--url` / `BEICHEN_SEED_BANK_URL` or
//! GUI settings) and authenticate via Discord OAuth loopback when the server requires staff/host auth.

use std::sync::Arc;
use std::time::{Duration, Instant};

use mc_worldgen::WorldgenConfig;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::biome::{BiomeCategory, BiomeId};
use crate::search::{
    FilterCondition, SearchBackend, SearchProgress, SeedFilter, SeedMetrics,
};
use crate::structures::{StructureKind, StructureMask};
use crate::vanilla_engine::{
    VanillaWorldHandle, count_nether_complexes_exact, evaluate_arena_00_stats,
    evaluate_border_band_stats, search_vanilla_seeds_with_options,
};

/// Standard worldborder diameters (in blocks, `W x W`, radius `R = W / 2`) supported by the bank.
pub const SUPPORTED_BORDER_SIZES: [i32; 7] = [1500, 2000, 3000, 4000, 5000, 6000, 7000];

/// Minimum Village count required in EACH of the 4 quadrants (`NW`, `NE`, `SW`, `SE`)
/// for a given worldborder diameter (`W x W`). More villages strictly raise the quality score.
pub fn min_villages_per_quadrant(border_size: i32) -> usize {
    match border_size {
        ..=1750 => 1,
        1751..=2500 => 2,
        2501..=3500 => 4,
        3501..=4500 => 6,
        4501..=5500 => 8,
        5501..=6500 => 10,
        _ => 12,
    }
}

/// Natural upper cap used for the `minimal_ancients` fallback when strict `0` Ancient Cities
/// cannot be found naturally on huge (`5000..=7000`) worldborders.
pub fn minimal_ancient_cap(border_size: i32) -> usize {
    match border_size {
        ..=3500 => 1,
        3501..=4500 => 2,
        4501..=5500 => 4,
        5501..=6500 => 7,
        _ => 11,
    }
}

/// Ancient City policy for Seed Bank filtering & scanning.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AncientPolicy {
    #[default]
    Any,
    /// Strict 0 Ancient Cities inside the worldborder (`±R`).
    NoAncients,
    /// Lowest natural Ancient City count (≤ `minimal_ancient_cap(border_size)` and none near `0,0`).
    MinimalAncients,
    /// At least 1 Ancient City inside the worldborder.
    WithAncients,
    /// At least 1 Ancient City directly underneath `0,0` (within `±220` blocks).
    CenterAncient,
}

impl AncientPolicy {
    pub const ALL: [Self; 5] = [
        Self::Any,
        Self::NoAncients,
        Self::MinimalAncients,
        Self::WithAncients,
        Self::CenterAncient,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::NoAncients => "no_ancients",
            Self::MinimalAncients => "minimal_ancients",
            Self::WithAncients => "with_ancients",
            Self::CenterAncient => "center_ancient",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Any => "Any Ancients",
            Self::NoAncients => "No Ancient Cities (0)",
            Self::MinimalAncients => "Minimal Ancients",
            Self::WithAncients => "With Ancient Cities",
            Self::CenterAncient => "Ancient City at 0,0",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "any" | "all" => Ok(Self::Any),
            "no" | "none" | "0" | "no_ancients" | "no_ancient" => Ok(Self::NoAncients),
            "min" | "minimal" | "low" | "minimal_ancients" | "low_ancients" => {
                Ok(Self::MinimalAncients)
            }
            "with" | "yes" | "with_ancients" | "ancients" => Ok(Self::WithAncients),
            "center" | "00" | "center_ancient" | "ancient_00" => Ok(Self::CenterAncient),
            other => Err(format!(
                "unknown ancient policy '{other}' (expected any|no_ancients|minimal_ancients|with_ancients|center_ancient)"
            )),
        }
    }
}

/// Optional `0,0` (`200x200`) center variant filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CenterVariant {
    #[default]
    Any,
    /// Clean playable `0,0` (minimal water, non-harsh).
    Clean,
    /// Scenic mountain / meadow / cherry centerpiece at `0,0` (still minimal water).
    Mountain,
    /// Trial Chamber underneath `0,0` (`±220`).
    TrialBelow,
    /// Ancient City underneath `0,0` (`±220`).
    AncientBelow,
}

impl CenterVariant {
    pub const ALL: [Self; 5] = [
        Self::Any,
        Self::Clean,
        Self::Mountain,
        Self::TrialBelow,
        Self::AncientBelow,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Clean => "center_clean",
            Self::Mountain => "center_mountain",
            Self::TrialBelow => "center_trial",
            Self::AncientBelow => "center_ancient",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Any => "Any 0,0",
            Self::Clean => "Clean 0,0",
            Self::Mountain => "Mountain 0,0",
            Self::TrialBelow => "Trial Chamber at 0,0",
            Self::AncientBelow => "Ancient City at 0,0",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "any" | "all" => Ok(Self::Any),
            "clean" | "flat" | "center_clean" => Ok(Self::Clean),
            "mountain" | "mountains" | "peaks" | "center_mountain" => Ok(Self::Mountain),
            "trial" | "trials" | "trial_below" | "center_trial" => Ok(Self::TrialBelow),
            "ancient" | "ancient_below" | "center_ancient" => Ok(Self::AncientBelow),
            other => Err(format!(
                "unknown center variant '{other}' (expected any|clean|mountain|trial|ancient)"
            )),
        }
    }
}

/// Lush, scenic biomes for the inner worldborder scatter band: wood + grass for passive animals.
#[inline]
pub fn is_lush_scatter_biome(b: BiomeId) -> bool {
    matches!(
        b,
        BiomeId::Plains
            | BiomeId::SunflowerPlains
            | BiomeId::Meadow
            | BiomeId::CherryGrove
            | BiomeId::Grove
            | BiomeId::Forest
            | BiomeId::FlowerForest
            | BiomeId::BirchForest
            | BiomeId::OldGrowthBirchForest
            | BiomeId::DarkForest
            | BiomeId::DappledForest
            | BiomeId::Taiga
            | BiomeId::OldGrowthPineTaiga
            | BiomeId::OldGrowthSpruceTaiga
            | BiomeId::Savanna
            | BiomeId::SavannaPlateau
            | BiomeId::WindsweptSavanna
            | BiomeId::Jungle
            | BiomeId::SparseJungle
            | BiomeId::BambooJungle
            | BiomeId::WindsweptHills
            | BiomeId::WindsweptForest
    )
}

/// Harsh / barren / ocean biomes to reject on the inner worldborder scatter band.
#[inline]
pub fn is_harsh_scatter_biome(b: BiomeId) -> bool {
    matches!(b.category(), BiomeCategory::Ocean | BiomeCategory::Badlands)
        || matches!(
            b,
            BiomeId::MushroomFields
                | BiomeId::Desert
                | BiomeId::SnowyPlains
                | BiomeId::IceSpikes
                | BiomeId::SnowyTaiga
                | BiomeId::SnowyBeach
                | BiomeId::FrozenRiver
                | BiomeId::SnowySlopes
                | BiomeId::FrozenPeaks
                | BiomeId::JaggedPeaks
                | BiomeId::MangroveSwamp
                | BiomeId::StonyShore
        )
}

/// Scenic mountain/alpine biomes for the optional `center_mountain` 0,0 variant.
#[inline]
pub fn is_mountain_center_biome(b: BiomeId) -> bool {
    matches!(b.category(), BiomeCategory::Mountain)
        || matches!(
            b,
            BiomeId::Meadow
                | BiomeId::CherryGrove
                | BiomeId::Grove
                | BiomeId::SnowySlopes
                | BiomeId::FrozenPeaks
                | BiomeId::JaggedPeaks
                | BiomeId::StonyPeaks
                | BiomeId::WindsweptHills
                | BiomeId::WindsweptGravellyHills
                | BiomeId::WindsweptForest
        )
}

/// Water / wet shore biomes penalized inside the `200x200` `0,0` meetup arena.
#[inline]
pub fn is_arena_water_biome(b: BiomeId) -> bool {
    matches!(b.category(), BiomeCategory::Ocean)
        || matches!(
            b,
            BiomeId::River
                | BiomeId::FrozenRiver
                | BiomeId::Beach
                | BiomeId::SnowyBeach
                | BiomeId::StonyShore
                | BiomeId::Swamp
                | BiomeId::MangroveSwamp
        )
}

/// Biomes hard-banned anywhere inside the `200x200` `0,0` meetup arena.
#[inline]
pub fn is_arena_banned_biome(b: BiomeId) -> bool {
    matches!(b.category(), BiomeCategory::Ocean)
        || matches!(
            b,
            BiomeId::MushroomFields | BiomeId::MangroveSwamp | BiomeId::IceSpikes
        )
}

/// Dual-ring inner border geometry `(outer_r, inner_r, step)` for a given border radius `r`.
pub fn border_band_geometry(radius: i32) -> (i32, i32, i32) {
    let r = radius.max(256);
    let outer = ((r as f32) * 0.96).round() as i32;
    let inner = ((r as f32) * 0.85).round() as i32;
    // Target ~40..64 samples per edge so both rings stay fast (4..8 GPU batches of 64)
    let step = ((2 * outer) / 48).clamp(32, 160);
    (outer, inner, step)
}

/// Build a tough, border-aware Vanilla 26.4 UHC Seed Bank filter for `border_size` (`1500..=7000`).
pub fn build_bank_filter(
    border_size: i32,
    ancient_policy: AncientPolicy,
    center_variant: CenterVariant,
) -> SeedFilter {
    let r = (border_size / 2).max(256);
    let (outer_r, inner_r, band_step) = border_band_geometry(r);
    let min_v_quad = min_villages_per_quadrant(border_size);
    let nether_r = (r / 8).clamp(400, 1000);
    let sample_step = if r <= 1000 {
        48
    } else if r <= 2000 {
        64
    } else if r <= 3000 {
        96
    } else {
        112
    };

    let min_mtn_00 = if center_variant == CenterVariant::Mountain {
        Some(24.0)
    } else {
        None
    };

    // Border-scaled quality gates: larger maps span 5-8 full climate zones around their
    // 20-28 km border loop, so band tolerances scale realistically with perimeter length
    // while keeping the tough quadrant-village minimums (1, 2, 4, 6, 8, 10, 12 / quad)
    // and strict low-water 0,0 (200x200) arena intact. Top-scoring seeds still bubble to the top.
    let (min_lush, max_harsh, max_run, max_ocean): (f32, f32, usize, f32) = match border_size {
        ..=2000 => (76.0, 12.0, 3, 14.0),
        2001..=3500 => (64.0, 24.0, 5, 18.0),
        3501..=4500 => (58.0, 28.0, 6, 20.0),
        4501..=5500 => (54.0, 32.0, 7, 22.0),
        5501..=6500 => (52.0, 34.0, 8, 24.0),
        _ => (50.0, 36.0, 9, 25.0),
    };

    let mut conditions = vec![
        FilterCondition::CenterArena {
            radius: 100,
            max_water_pct: 6.5,
            min_mountain_pct: min_mtn_00,
        },
        FilterCondition::BorderInnerBand {
            outer_radius: outer_r,
            inner_radius: inner_r,
            step: band_step,
            min_lush_pct: min_lush,
            max_harsh_pct: max_harsh,
            max_run,
        },
        FilterCondition::StructureQuadrants {
            structure: StructureKind::Village,
            max_radius: r,
            min_per_quadrant: min_v_quad,
            min_total: min_v_quad * 4,
            max_total: None,
        },
        FilterCondition::BiomeCoverage {
            biomes: vec![],
            categories: vec![BiomeCategory::Ocean],
            min_pct: None,
            max_pct: Some(max_ocean),
        },
        FilterCondition::NetherComplexes {
            radius: nether_r,
            min_fortresses: 1,
            min_bastions: 1,
        },
    ];

    match ancient_policy {
        AncientPolicy::Any => {}
        AncientPolicy::NoAncients => {
            conditions.push(FilterCondition::StructureQuadrants {
                structure: StructureKind::AncientCity,
                max_radius: r,
                min_per_quadrant: 0,
                min_total: 0,
                max_total: Some(0),
            });
        }
        AncientPolicy::MinimalAncients => {
            conditions.push(FilterCondition::StructureQuadrants {
                structure: StructureKind::AncientCity,
                max_radius: r,
                min_per_quadrant: 0,
                min_total: 0,
                max_total: Some(minimal_ancient_cap(border_size)),
            });
            // Also keep 0,0 free of Ancient Cities for minimal_ancients
            conditions.push(FilterCondition::StructureQuadrants {
                structure: StructureKind::AncientCity,
                max_radius: 256,
                min_per_quadrant: 0,
                min_total: 0,
                max_total: Some(0),
            });
        }
        AncientPolicy::WithAncients => {
            conditions.push(FilterCondition::StructureQuadrants {
                structure: StructureKind::AncientCity,
                max_radius: r,
                min_per_quadrant: 0,
                min_total: 1,
                max_total: None,
            });
        }
        AncientPolicy::CenterAncient => {
            conditions.push(FilterCondition::StructureQuadrants {
                structure: StructureKind::AncientCity,
                max_radius: 220,
                min_per_quadrant: 0,
                min_total: 1,
                max_total: None,
            });
        }
    }

    match center_variant {
        CenterVariant::TrialBelow => {
            conditions.push(FilterCondition::StructureQuadrants {
                structure: StructureKind::TrialChambers,
                max_radius: 220,
                min_per_quadrant: 0,
                min_total: 1,
                max_total: None,
            });
        }
        CenterVariant::AncientBelow if ancient_policy != AncientPolicy::CenterAncient => {
            conditions.push(FilterCondition::StructureQuadrants {
                structure: StructureKind::AncientCity,
                max_radius: 220,
                min_per_quadrant: 0,
                min_total: 1,
                max_total: None,
            });
        }
        _ => {}
    }

    SeedFilter {
        radius: r,
        sample_step,
        conditions,
    }
}

/// Compact biome share item serialized into Seed Bank records.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BankBiomeShare {
    pub biome: String,
    pub percent: f32,
}

/// Full curated Seed Bank record shared across CLI, GUI, and remote Seed Bank API.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SeedBankRecord {
    /// Decimal string representation of the signed 64-bit seed (safe for JSON/JS).
    pub seed: String,
    pub mc_version: String,
    pub border_size: i32,
    pub border_radius: i32,
    pub quality_score: f32,
    pub origin_biome: String,
    pub center_style: String,
    pub water_00_pct: f32,
    pub border_lush_pct: f32,
    pub border_harsh_pct: f32,
    pub ocean_pct: f32,
    pub open_land_pct: f32,
    pub forest_pct: f32,
    pub distinct_land_biomes: usize,
    pub villages_total: usize,
    pub villages_nw: usize,
    pub villages_ne: usize,
    pub villages_sw: usize,
    pub villages_se: usize,
    pub ancient_cities: usize,
    pub ancient_near_00: bool,
    pub trial_near_00: bool,
    pub nether_fortresses: usize,
    pub nether_bastions: usize,
    pub tags: Vec<String>,
    #[serde(default)]
    pub top_biomes: Vec<BankBiomeShare>,
    #[serde(default)]
    pub used_count: u32,
    #[serde(default)]
    pub last_used_at: Option<String>,
    #[serde(default)]
    pub claimed_by: Option<String>,
}

/// Compute exact bank metadata, village-weighted tough quality score, and auto-tags for a verified seed.
pub fn evaluate_bank_record(
    handle: &VanillaWorldHandle,
    border_size: i32,
    metrics: &SeedMetrics,
) -> SeedBankRecord {
    let r = (border_size / 2).max(256);
    let (outer_r, inner_r, band_step) = border_band_geometry(r);
    let arena = evaluate_arena_00_stats(handle, 100);
    let band = evaluate_border_band_stats(handle, outer_r, inner_r, band_step);

    // Count exact Villages in each quadrant (reuse metrics.structures if Villages are already populated
    // for at least ±r, otherwise compute directly via fast SurfaceClimateGenerator).
    let mut v_nw = 0usize;
    let mut v_ne = 0usize;
    let mut v_sw = 0usize;
    let mut v_se = 0usize;
    let villages = if metrics.radius >= r
        && metrics.structures.iter().any(|s| s.kind == StructureKind::Village)
    {
        metrics
            .structures
            .iter()
            .filter(|s| s.kind == StructureKind::Village && s.x.abs() <= r && s.z.abs() <= r)
            .map(|s| (s.x, s.z))
            .collect::<Vec<_>>()
    } else {
        handle
            .structures_in_rect_fast(-r, -r, r, r, StructureMask::NONE.with(StructureKind::Village))
            .into_iter()
            .map(|s| (s.x, s.z))
            .collect()
    };
    for (vx, vz) in &villages {
        match (*vx >= 0, *vz >= 0) {
            (false, false) => v_nw += 1,
            (true, false) => v_ne += 1,
            (false, true) => v_sw += 1,
            (true, true) => v_se += 1,
        }
    }
    let v_tot = v_nw + v_ne + v_sw + v_se;
    let v_min = v_nw.min(v_ne).min(v_sw).min(v_se);
    let v_max = v_nw.max(v_ne).max(v_sw).max(v_se);

    // Exact Ancient Cities inside ±r and near 0,0 (±220), plus Trial Chambers near 0,0 (±220).
    let ancients = handle.structures_in_rect_fast(
        -r,
        -r,
        r,
        r,
        StructureMask::NONE.with(StructureKind::AncientCity),
    );
    let ancient_cities = ancients.len();
    let ancient_near_00 = ancients
        .iter()
        .any(|s| s.x.abs() <= 220 && s.z.abs() <= 220);

    let trials_00 = handle.structures_in_rect_fast(
        -220,
        -220,
        220,
        220,
        StructureMask::NONE.with(StructureKind::TrialChambers),
    );
    let trial_near_00 = !trials_00.is_empty();

    let nether_r = (r / 8).clamp(400, 1000);
    let (nether_fortresses, nether_bastions) =
        count_nether_complexes_exact(handle.effective_seed, nether_r);

    let center_style = if arena.cherry_hits > 0 {
        "cherry"
    } else if arena.mountain_pct >= 24.0 {
        "mountain"
    } else if matches!(
        metrics.origin_biome,
        BiomeId::Plains | BiomeId::SunflowerPlains | BiomeId::Meadow
    ) {
        "open_plains"
    } else if matches!(
        metrics.origin_biome.category(),
        BiomeCategory::Forest | BiomeCategory::Taiga
    ) {
        "forest"
    } else if matches!(metrics.origin_biome.category(), BiomeCategory::Savanna) {
        "savanna"
    } else {
        "mixed"
    };

    // Tough Village-weighted quality score (0..100), normalized cleanly for border size:
    // Rewards abundant, evenly distributed villages, lush wood+animal inner borders,
    // and near-zero-water scenic 0,0 arenas.
    let min_v_quad = min_villages_per_quadrant(border_size);
    let min_v_tot = (min_v_quad * 4) as f32;
    let excess_v = (v_tot as f32 - min_v_tot).max(0.0);
    let v_scale = (min_v_tot * 0.65).max(4.0);
    let village_bonus = (26.0 * (excess_v / v_scale).min(1.0))
        + (6.0 * ((v_min as f32 - min_v_quad as f32).max(0.0) / (min_v_quad as f32 * 0.5).max(2.0)).min(1.0));

    let spread = v_max.saturating_sub(v_min);
    let rel_spread = spread as f32 / (min_v_quad as f32).max(1.0);
    let balance_bonus = if rel_spread <= 0.25 {
        8.0
    } else if rel_spread <= 0.50 {
        6.0
    } else if rel_spread <= 0.75 {
        3.5
    } else {
        1.0
    };

    let (base_lush, base_harsh): (f32, f32) = match border_size {
        ..=2000 => (76.0, 12.0),
        2001..=3500 => (64.0, 24.0),
        3501..=4500 => (58.0, 28.0),
        4501..=5500 => (54.0, 32.0),
        5501..=6500 => (52.0, 34.0),
        _ => (50.0, 36.0),
    };
    let border_bonus = ((band.lush_pct - base_lush) * 0.45).clamp(0.0, 11.0)
        + ((base_harsh - band.harsh_pct).max(0.0) * 0.25).clamp(0.0, 5.0);

    let arena_bonus = if arena.water_pct <= 0.1 {
        9.0
    } else if arena.water_pct <= 2.5 {
        7.0
    } else if arena.water_pct <= 5.0 {
        4.5
    } else {
        1.5
    } + if matches!(center_style, "open_plains" | "cherry" | "forest" | "mountain") {
        2.0
    } else {
        0.0
    };

    let macro_bonus = ((22.0 - metrics.ocean_pct).max(0.0) * 0.22).min(4.0)
        + ((metrics.distinct_land_biomes.min(20) as f32) * 0.22);

    let quality_score =
        (43.0 + village_bonus + balance_bonus + border_bonus + arena_bonus + macro_bonus)
            .clamp(0.0, 100.0);

    let mut tags = Vec::new();
    if ancient_cities == 0 {
        tags.push("no_ancients".to_string());
    } else {
        tags.push("with_ancients".to_string());
        if ancient_cities <= minimal_ancient_cap(border_size) && !ancient_near_00 {
            tags.push("minimal_ancients".to_string());
        }
        if ancient_cities >= 4 {
            tags.push("many_ancients".to_string());
        }
    }
    if ancient_near_00 {
        tags.push("center_ancient".to_string());
    }
    if trial_near_00 {
        tags.push("center_trial".to_string());
    }
    if arena.water_pct <= 4.5 && arena.banned_hits == 0 {
        tags.push("center_clean".to_string());
    }
    if arena.mountain_pct >= 24.0 {
        tags.push("center_mountain".to_string());
    }
    if arena.cherry_hits > 0 {
        tags.push("center_cherry".to_string());
    }
    if spread <= 2 && v_min >= min_v_quad {
        tags.push("quad_balanced".to_string());
    }
    if v_tot as f32 >= min_v_tot * 1.4 {
        tags.push("village_rich".to_string());
    }
    if band.lush_pct >= 86.0 && band.harsh_pct <= 6.0 {
        tags.push("lush_border".to_string());
    }

    let top_biomes = metrics
        .top_biomes
        .iter()
        .take(8)
        .map(|b| BankBiomeShare {
            biome: b.biome.short_name().to_string(),
            percent: (b.percent * 10.0).round() / 10.0,
        })
        .collect();

    SeedBankRecord {
        seed: handle.seed.to_string(),
        mc_version: "26.4".to_string(),
        border_size,
        border_radius: r,
        quality_score: (quality_score * 10.0).round() / 10.0,
        origin_biome: metrics.origin_biome.short_name().to_string(),
        center_style: center_style.to_string(),
        water_00_pct: (arena.water_pct * 10.0).round() / 10.0,
        border_lush_pct: (band.lush_pct * 10.0).round() / 10.0,
        border_harsh_pct: (band.harsh_pct * 10.0).round() / 10.0,
        ocean_pct: (metrics.ocean_pct * 10.0).round() / 10.0,
        open_land_pct: (metrics.open_land_pct * 10.0).round() / 10.0,
        forest_pct: (metrics.forest_pct * 10.0).round() / 10.0,
        distinct_land_biomes: metrics.distinct_land_biomes,
        villages_total: v_tot,
        villages_nw: v_nw,
        villages_ne: v_ne,
        villages_sw: v_sw,
        villages_se: v_se,
        ancient_cities,
        ancient_near_00,
        trial_near_00,
        nether_fortresses,
        nether_bastions,
        tags,
        top_biomes,
        used_count: 0,
        last_used_at: None,
        claimed_by: None,
    }
}

/// Summary of a GPU/CPU `bank-scan` run.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BankScanResult {
    pub border_size: i32,
    pub ancient_policy: String,
    pub center_variant: String,
    pub evaluated: u64,
    pub matched: usize,
    pub elapsed_ms: f64,
    pub seeds_per_sec: f64,
    pub backend_used: String,
    pub records: Vec<SeedBankRecord>,
}

/// Run a time- and candidate-bounded Seed Bank scan using GPU (or CPU) screening + exact
/// `mc-worldgen` verification and auto-tagging.
#[allow(clippy::too_many_arguments)]
pub fn run_bank_scan(
    border_size: i32,
    ancient_policy: AncientPolicy,
    center_variant: CenterVariant,
    start_seed: i64,
    target_matches: usize,
    max_candidates: u64,
    max_seconds: u64,
    threads: usize,
    config: WorldgenConfig,
    backend: SearchBackend,
    progress: Arc<SearchProgress>,
) -> Result<BankScanResult, String> {
    let filter = build_bank_filter(border_size, ancient_policy, center_variant);
    let started = Instant::now();
    let deadline = if max_seconds > 0 {
        Some(started + Duration::from_secs(max_seconds))
    } else {
        None
    };

    // Process in bounded windows (2,097,152 seeds per window on GPU, 25,000 on CPU) so
    // `max_seconds` is enforced cleanly even for ultra-rare buckets like 4000x4000 no_ancients!
    let window_size: u64 = if matches!(backend, SearchBackend::Cpu) {
        25_000
    } else {
        2_097_152
    };
    let mut records: Vec<SeedBankRecord> = Vec::with_capacity(target_matches.min(4096));
    let mut total_eval: u64 = 0;
    let mut backend_used = String::new();

    while total_eval < max_candidates
        && records.len() < target_matches
        && !progress.cancel.load(std::sync::atomic::Ordering::Relaxed)
    {
        if let Some(dl) = deadline {
            if Instant::now() >= dl {
                break;
            }
        }
        let chunk_cands = (max_candidates - total_eval).min(window_size);
        let remaining = target_matches.saturating_sub(records.len());
        let cur_start = start_seed.wrapping_add(total_eval as i64);
        let sub_prog = SearchProgress::new();
        let stats = search_vanilla_seeds_with_options(
            cur_start,
            &filter,
            remaining,
            chunk_cands,
            threads,
            sub_prog,
            config,
            backend,
        )?;
        total_eval += stats.evaluated;
        if backend_used.is_empty() {
            backend_used = stats.backend_used;
        }
        if !stats.matches.is_empty() {
            let batch_recs: Vec<SeedBankRecord> = stats
                .matches
                .par_iter()
                .filter_map(|m| {
                    let h = VanillaWorldHandle::new_with_config(m.seed, config).ok()?;
                    Some(evaluate_bank_record(&h, border_size, &m.metrics))
                })
                .collect();
            records.extend(batch_recs);
        }
        progress
            .evaluated
            .store(total_eval, std::sync::atomic::Ordering::Relaxed);
        progress
            .matched
            .store(records.len() as u64, std::sync::atomic::Ordering::Relaxed);
    }

    records.truncate(target_matches);
    records.sort_by(|a, b| {
        b.quality_score
            .partial_cmp(&a.quality_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.villages_total.cmp(&a.villages_total))
    });

    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    Ok(BankScanResult {
        border_size,
        ancient_policy: ancient_policy.as_str().to_string(),
        center_variant: center_variant.as_str().to_string(),
        evaluated: total_eval,
        matched: records.len(),
        elapsed_ms,
        seeds_per_sec: total_eval as f64 / (elapsed_ms / 1000.0).max(1e-6),
        backend_used,
        records,
    })
}

// ---------------------------------------------------------------------------
// Generic HTTP Seed Bank Client + Loopback Discord OAuth (opt-in `bank` feature)
// ---------------------------------------------------------------------------

#[cfg(feature = "bank")]
pub mod client {
    use super::*;
    use rand::RngCore;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;

    /// Validate a Seed Bank server base URL.
    ///
    /// Requires `https://` for all remote hosts so Bearer tokens and OAuth exchange codes
    /// never traverse plaintext HTTP, and blocks non-HTTP URI schemes (`file://`, `javascript:`,
    /// etc.) before launching the system browser. Loopback `http://127.0.0.1` / `http://localhost`
    /// is permitted strictly for local development and testing.
    pub fn validate_bank_url(raw: &str) -> Result<String, String> {
        let trimmed = raw.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return Err("enter a Seed Bank server URL first".to_string());
        }
        if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("Seed Bank URL must not contain whitespace or control characters".to_string());
        }
        if trimmed.contains('?') || trimmed.contains('#') {
            return Err("Seed Bank base URL must not contain query or fragment parts".to_string());
        }
        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("https://") {
            let authority = rest.split('/').next().unwrap_or("");
            if authority.is_empty()
                || authority.starts_with(':')
                || authority.contains('@')
            {
                return Err("Seed Bank URL has an invalid host".to_string());
            }
            return Ok(trimmed.to_string());
        }
        if let Some(rest) = lower.strip_prefix("http://") {
            let authority = rest.split('/').next().unwrap_or("");
            let host = authority.split(':').next().unwrap_or("");
            if matches!(host, "127.0.0.1" | "localhost") && !authority.contains('@') {
                return Ok(trimmed.to_string());
            }
            return Err(
                "Seed Bank URL must use https:// (plaintext http:// is only allowed on localhost)"
                    .to_string(),
            );
        }
        Err("Seed Bank URL must start with https://".to_string())
    }

    fn html_escape(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for ch in s.chars() {
            match ch {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' => out.push_str("&quot;"),
                '\'' => out.push_str("&#39;"),
                _ => out.push(ch),
            }
        }
        out
    }

    fn constant_time_eq(a: &str, b: &str) -> bool {
        let ab = a.as_bytes();
        let bb = b.as_bytes();
        if ab.len() != bb.len() {
            return false;
        }
        let mut diff = 0u8;
        for (&x, &y) in ab.iter().zip(bb.iter()) {
            diff |= x ^ y;
        }
        diff == 0
    }

    /// Persisted local Seed Bank connection configuration (stored in user config dir, never in repo).
    #[derive(Clone, Debug, Default, Serialize, Deserialize)]
    pub struct BankConfig {
        pub bank_url: String,
        #[serde(default)]
        pub token: String,
        #[serde(default)]
        pub username: String,
        #[serde(default)]
        pub role_label: String,
    }

    impl BankConfig {
        pub fn config_path() -> PathBuf {
            #[cfg(windows)]
            let base = std::env::var_os("APPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."));
            #[cfg(not(windows))]
            let base = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
                .unwrap_or_else(|| PathBuf::from("."));
            base.join("BeichenBiomes").join("bank_config.json")
        }

        pub fn load() -> Self {
            let mut cfg: Self = std::fs::read_to_string(Self::config_path())
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
            if cfg.bank_url.is_empty() {
                if let Ok(env_url) = std::env::var("BEICHEN_SEED_BANK_URL") {
                    if let Ok(valid) = validate_bank_url(&env_url) {
                        cfg.bank_url = valid;
                    }
                }
            }
            // Optional portable sidecar next to the executable (e.g. `beichenbiomes-bank.json`
            // containing `{"bank_url": "https://..."}`) so server operators can ship a pre-pointed
            // bundle without hardcoding any server URL or storing user tokens beside the binary.
            if cfg.bank_url.is_empty() {
                if let Some(sidecar_url) = Self::load_sidecar_bank_url() {
                    cfg.bank_url = sidecar_url;
                }
            }
            if cfg.token.is_empty() {
                if let Ok(env_tok) = std::env::var("BEICHEN_SEED_BANK_TOKEN") {
                    cfg.token = env_tok.trim().to_string();
                }
            }
            cfg
        }

        fn load_sidecar_bank_url() -> Option<String> {
            #[derive(Deserialize)]
            struct Sidecar {
                #[serde(default)]
                bank_url: String,
            }
            let exe = std::env::current_exe().ok()?;
            let parent = exe.parent()?;
            let path = parent.join("beichenbiomes-bank.json");
            let text = std::fs::read_to_string(&path).ok()?;
            let parsed: Sidecar = serde_json::from_str(&text).ok()?;
            validate_bank_url(&parsed.bank_url).ok()
        }

        pub fn save(&self) -> Result<(), String> {
            let p = Self::config_path();
            if let Some(dir) = p.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("create config dir: {e}"))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
                }
            }
            let body =
                serde_json::to_string_pretty(self).map_err(|e| format!("encode config: {e}"))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .mode(0o600)
                    .open(&p)
                    .map_err(|e| format!("open {}: {e}", p.display()))?;
                f.write_all(body.as_bytes())
                    .map_err(|e| format!("write {}: {e}", p.display()))?;
                let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
                Ok(())
            }
            #[cfg(not(unix))]
            {
                std::fs::write(&p, body).map_err(|e| format!("write {}: {e}", p.display()))
            }
        }

        pub fn is_signed_in(&self) -> bool {
            !self.bank_url.trim().is_empty() && !self.token.trim().is_empty()
        }
    }

    #[derive(Clone, Debug, Default, Serialize, Deserialize)]
    pub struct BankQuery {
        pub border_size: Option<i32>,
        pub ancient_policy: AncientPolicy,
        pub center_variant: CenterVariant,
        pub min_score: Option<f32>,
        pub min_villages: Option<usize>,
        pub unused_only: bool,
        pub tag: Option<String>,
        pub sort: String,
        pub limit: usize,
        pub offset: usize,
    }

    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct BankWhoami {
        pub authenticated: bool,
        #[serde(default)]
        pub discord_id: String,
        #[serde(default)]
        pub username: String,
        #[serde(default)]
        pub role_label: String,
    }

    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct BankBucketStat {
        pub border_size: i32,
        pub total: u64,
        pub unused: u64,
        pub no_ancients: u64,
        pub minimal_ancients: u64,
        pub with_ancients: u64,
        pub center_ancient: u64,
        pub center_trial: u64,
        pub center_mountain: u64,
        pub top_score: f32,
    }

    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct BankStatsResponse {
        pub total_seeds: u64,
        pub total_unused: u64,
        pub buckets: Vec<BankBucketStat>,
    }

    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct BankListResponse {
        pub total: u64,
        pub seeds: Vec<SeedBankRecord>,
    }

    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct BankPushResponse {
        pub inserted: u64,
        pub updated: u64,
        pub total_received: u64,
    }

    /// Synchronous HTTP client for a remote BeichenBiomes Seed Bank API.
    pub struct BankClient {
        base_url: String,
        token: String,
        agent: ureq::Agent,
    }

    impl BankClient {
        pub fn new(base_url: impl Into<String>, token: impl Into<String>) -> Self {
            let agent = ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(10))
                .timeout(Duration::from_secs(30))
                .user_agent(concat!("BeichenBiomes/", env!("CARGO_PKG_VERSION")))
                .build();
            Self {
                base_url: base_url.into().trim().trim_end_matches('/').to_string(),
                token: token.into().trim().to_string(),
                agent,
            }
        }

        fn checked_base(&self) -> Result<String, String> {
            validate_bank_url(&self.base_url)
        }

        fn apply_auth(&self, req: ureq::Request) -> ureq::Request {
            if !self.token.is_empty() {
                req.set("Authorization", &format!("Bearer {}", self.token))
            } else {
                req
            }
        }

        fn map_err(op: &str, err: ureq::Error) -> String {
            match err {
                ureq::Error::Status(code, resp) => {
                    let body = resp.into_string().unwrap_or_default();
                    let snippet: String = body.chars().take(240).collect();
                    format!("{op}: HTTP {code} — {snippet}")
                }
                ureq::Error::Transport(t) => format!("{op}: network error — {t}"),
            }
        }

        pub fn whoami(&self) -> Result<BankWhoami, String> {
            let base = self.checked_base()?;
            let url = format!("{base}/whoami");
            let resp = self
                .apply_auth(self.agent.get(&url))
                .call()
                .map_err(|e| Self::map_err("whoami", e))?;
            resp.into_json()
                .map_err(|e| format!("whoami json: {e}"))
        }

        pub fn stats(&self) -> Result<BankStatsResponse, String> {
            let base = self.checked_base()?;
            let url = format!("{base}/stats");
            let resp = self
                .apply_auth(self.agent.get(&url))
                .call()
                .map_err(|e| Self::map_err("stats", e))?;
            resp.into_json()
                .map_err(|e| format!("stats json: {e}"))
        }

        pub fn query_seeds(&self, q: &BankQuery) -> Result<BankListResponse, String> {
            let base = self.checked_base()?;
            let url = format!("{base}/seeds");
            let mut req = self.apply_auth(self.agent.get(&url));
            if let Some(bs) = q.border_size {
                req = req.query("border_size", &bs.to_string());
            }
            if q.ancient_policy != AncientPolicy::Any {
                req = req.query("ancients", q.ancient_policy.as_str());
            }
            if q.center_variant != CenterVariant::Any {
                req = req.query("center", q.center_variant.as_str());
            }
            if let Some(ms) = q.min_score {
                req = req.query("min_score", &format!("{ms:.1}"));
            }
            if let Some(mv) = q.min_villages {
                req = req.query("min_villages", &mv.to_string());
            }
            if q.unused_only {
                req = req.query("unused_only", "1");
            }
            if let Some(ref tag) = q.tag {
                if !tag.trim().is_empty() {
                    req = req.query("tag", tag.trim());
                }
            }
            if !q.sort.is_empty() {
                req = req.query("sort", &q.sort);
            }
            req = req.query("limit", &q.limit.clamp(1, 500).to_string());
            req = req.query("offset", &q.offset.to_string());
            let resp = req.call().map_err(|e| Self::map_err("query_seeds", e))?;
            resp.into_json()
                .map_err(|e| format!("query_seeds json: {e}"))
        }

        pub fn push_batch(&self, records: &[SeedBankRecord]) -> Result<BankPushResponse, String> {
            let base = self.checked_base()?;
            let url = format!("{base}/seeds/batch");
            let payload = serde_json::json!({ "seeds": records });
            let resp = self
                .apply_auth(self.agent.post(&url))
                .send_json(payload)
                .map_err(|e| Self::map_err("push_batch", e))?;
            resp.into_json()
                .map_err(|e| format!("push_batch json: {e}"))
        }

        pub fn claim_seed(&self, seed: &str, border_size: i32, note: &str) -> Result<(), String> {
            let base = self.checked_base()?;
            let url = format!("{base}/seeds/{}/claim", seed.trim());
            let payload = serde_json::json!({ "border_size": border_size, "note": note });
            self.apply_auth(self.agent.post(&url))
                .send_json(payload)
                .map_err(|e| Self::map_err("claim_seed", e))?;
            Ok(())
        }

        /// Best-effort server-side Bearer token revocation on Sign out.
        pub fn logout(&self) -> Result<(), String> {
            if self.token.is_empty() {
                return Ok(());
            }
            let base = self.checked_base()?;
            let url = format!("{base}/auth/logout");
            self.apply_auth(self.agent.post(&url))
                .call()
                .map_err(|e| Self::map_err("logout", e))?;
            Ok(())
        }
    }

    /// Result returned by the localhost loopback Discord OAuth callback.
    #[derive(Clone, Debug)]
    pub struct DesktopOAuthResult {
        pub token: String,
        pub username: String,
        pub role_label: String,
    }

    #[derive(Deserialize)]
    struct DesktopExchangeResponse {
        token: String,
        #[serde(default)]
        username: String,
        #[serde(default)]
        role_label: String,
    }

    fn exchange_desktop_code(
        base_url: &str,
        code: &str,
        state: &str,
    ) -> Result<DesktopOAuthResult, String> {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .user_agent(concat!("BeichenBiomes/", env!("CARGO_PKG_VERSION")))
            .build();
        let url = format!("{base_url}/auth/desktop-exchange");
        let resp = agent
            .post(&url)
            .send_json(serde_json::json!({ "code": code, "state": state }))
            .map_err(|e| BankClient::map_err("desktop_exchange", e))?;
        let body: DesktopExchangeResponse = resp
            .into_json()
            .map_err(|e| format!("desktop_exchange json: {e}"))?;
        if body.token.trim().is_empty() {
            return Err("Seed Bank server returned an empty token".to_string());
        }
        Ok(DesktopOAuthResult {
            token: body.token.trim().to_string(),
            username: body.username,
            role_label: body.role_label,
        })
    }

    /// Start a localhost loopback listener (`127.0.0.1:0`) for desktop Discord OAuth login.
    /// Returns `(browser_login_url, receiver)` so the caller can open `browser_login_url` in
    /// the system browser and poll/recv without blocking the UI thread.
    ///
    /// Security properties:
    /// - Enforces HTTPS (or loopback for local dev) via [`validate_bank_url`].
    /// - Uses 32 CSPRNG bytes for the OAuth `state` parameter.
    /// - Receives only a 60-second single-use `code` on the loopback callback and exchanges it
    ///   for the real Bearer token over HTTPS `POST /auth/desktop-exchange` (never exposing
    ///   the token in browser URL history).
    /// - HTML-escapes all callback output and emits a restrictive `Content-Security-Policy`.
    pub fn start_desktop_oauth(
        bank_url: &str,
        timeout: Duration,
    ) -> Result<(String, std::sync::mpsc::Receiver<Result<DesktopOAuthResult, String>>), String>
    {
        let base = validate_bank_url(bank_url)?;
        let listener =
            TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind loopback OAuth: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("local_addr: {e}"))?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("set_nonblocking: {e}"))?;

        let mut state_bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut state_bytes);
        let state: String = state_bytes.iter().map(|b| format!("{b:02x}")).collect();
        let login_url = format!("{base}/auth/desktop-start?port={port}&state={state}");

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let deadline = Instant::now() + timeout;
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let mut buf = [0u8; 8192];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req_str = String::from_utf8_lossy(&buf[..n]);
                        let first_line = req_str.lines().next().unwrap_or("");
                        let path_q = first_line.split_whitespace().nth(1).unwrap_or("");
                        let query = path_q.split_once('?').map(|(_, q)| q).unwrap_or("");
                        let params = parse_query_params(query);
                        let got_state = params.get("state").cloned().unwrap_or_default();
                        let got_err = params.get("error").cloned().unwrap_or_default();
                        let got_code = params.get("code").cloned().unwrap_or_default();

                        let (ok, html) = if !got_err.is_empty() {
                            let safe_err = html_escape(&got_err);
                            (
                                Err(format!("Discord OAuth rejected: {got_err}")),
                                format!(
                                    "<!doctype html><html><body style='font-family:sans-serif;background:#111;color:#eee;padding:40px'><h2>Access Denied</h2><p>{safe_err}</p><p>You can close this tab.</p></body></html>"
                                ),
                            )
                        } else if !constant_time_eq(&got_state, &state) || got_code.is_empty() {
                            (
                                Err("OAuth state mismatch or missing authorization code".to_string()),
                                "<!doctype html><html><body style='font-family:sans-serif;background:#111;color:#eee;padding:40px'><h2>Login Error</h2><p>State mismatch or missing authorization code. Please try again from BeichenBiomes.</p></body></html>".to_string(),
                            )
                        } else {
                            match exchange_desktop_code(&base, &got_code, &state) {
                                Ok(auth_res) => {
                                    let safe_user = html_escape(&auth_res.username);
                                    let safe_role = html_escape(&auth_res.role_label);
                                    (
                                        Ok(auth_res),
                                        format!(
                                            "<!doctype html><html><body style='font-family:sans-serif;background:#0e141b;color:#e6edf3;padding:40px'><h2 style='color:#3fb950'>Signed in to BeichenBiomes Seed Bank!</h2><p>Authenticated as <b>{safe_user}</b> ({safe_role}).</p><p>You can close this tab and return to BeichenBiomes.</p></body></html>"
                                        ),
                                    )
                                }
                                Err(e) => {
                                    let safe_err = html_escape(&e);
                                    (
                                        Err(e),
                                        format!(
                                            "<!doctype html><html><body style='font-family:sans-serif;background:#111;color:#eee;padding:40px'><h2>Login Exchange Failed</h2><p>{safe_err}</p><p>Please try again from BeichenBiomes.</p></body></html>"
                                        ),
                                    )
                                }
                            }
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\n\
                             Content-Type: text/html; charset=utf-8\r\n\
                             Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\n\
                             X-Content-Type-Options: nosniff\r\n\
                             Referrer-Policy: no-referrer\r\n\
                             Cache-Control: no-store\r\n\
                             Content-Length: {}\r\n\
                             Connection: close\r\n\r\n{}",
                            html.len(),
                            html
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                        let _ = tx.send(ok);
                        return;
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if Instant::now() >= deadline {
                            let _ = tx.send(Err("Discord login timed out waiting for browser callback".to_string()));
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(80));
                    }
                    Err(e) => {
                        let _ = tx.send(Err(format!("loopback accept failed: {e}")));
                        return;
                    }
                }
            }
        });

        Ok((login_url, rx))
    }

    fn parse_query_params(query: &str) -> std::collections::HashMap<String, String> {
        let mut out = std::collections::HashMap::new();
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                out.insert(pct_decode(k), pct_decode(v));
            }
        }
        out
    }

    fn pct_decode(s: &str) -> String {
        let bytes = s.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'+' {
                out.push(b' ');
                i += 1;
            } else if bytes[i] == b'%' && i + 2 < bytes.len() {
                if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                    if let Ok(val) = u8::from_str_radix(hex, 16) {
                        out.push(val);
                        i += 3;
                        continue;
                    }
                }
                out.push(bytes[i]);
                i += 1;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    #[cfg(test)]
    mod security_tests {
        use super::*;

        #[test]
        fn validate_bank_url_enforces_https_and_allows_loopback() {
            assert_eq!(
                validate_bank_url("https://example.com/api/seedbank/").unwrap(),
                "https://example.com/api/seedbank"
            );
            assert_eq!(
                validate_bank_url("http://127.0.0.1:8077/api/seedbank").unwrap(),
                "http://127.0.0.1:8077/api/seedbank"
            );
            assert_eq!(
                validate_bank_url("http://localhost:8077/api").unwrap(),
                "http://localhost:8077/api"
            );
            assert!(validate_bank_url("http://example.com/api/seedbank").is_err());
            assert!(validate_bank_url("file:///etc/passwd").is_err());
            assert!(validate_bank_url("javascript:alert(1)").is_err());
            assert!(validate_bank_url("https://user:pass@example.com/api").is_err());
            assert!(validate_bank_url("https://example.com/api?x=1").is_err());
            assert!(validate_bank_url("https://example.com/api\r\nX-Inject: 1").is_err());
            assert!(validate_bank_url("").is_err());
        }

        #[test]
        fn html_escape_neutralizes_xss_payloads() {
            assert_eq!(
                html_escape("<script>alert(\"x\" & 'y')</script>"),
                "&lt;script&gt;alert(&quot;x&quot; &amp; &#39;y&#39;)&lt;/script&gt;"
            );
        }

        #[test]
        fn desktop_oauth_exchanges_code_and_escapes_callback_html() {
            // Mock local Seed Bank server supporting POST /auth/desktop-exchange
            let server = TcpListener::bind("127.0.0.1:0").unwrap();
            let srv_port = server.local_addr().unwrap().port();
            let srv_handle = std::thread::spawn(move || {
                let (mut s, _) = server.accept().unwrap();
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = s.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let hdrs = String::from_utf8_lossy(&raw[..pos]);
                            for line in hdrs.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(he) = header_end {
                        if raw.len() >= he + content_len {
                            break;
                        }
                    }
                }
                let req = String::from_utf8_lossy(&raw);
                assert!(req.starts_with("POST /auth/desktop-exchange "));
                assert!(req.contains("bsbc_test_single_use_code_123456"));
                let body = r#"{"token":"bsb_real_secret_token","username":"<Host>","role_label":"Admin & Dev"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes());
            });

            let base = format!("http://127.0.0.1:{srv_port}");
            let (login_url, rx) = start_desktop_oauth(&base, Duration::from_secs(5)).unwrap();
            let query = login_url.split_once('?').unwrap().1;
            let params = parse_query_params(query);
            let cb_port: u16 = params["port"].parse().unwrap();
            let state = params["state"].clone();
            assert_eq!(state.len(), 64);

            // Simulate browser redirected to loopback callback with ?state=...&code=...
            let mut cb = std::net::TcpStream::connect(("127.0.0.1", cb_port)).unwrap();
            let req = format!(
                "GET /callback?state={state}&code=bsbc_test_single_use_code_123456 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"
            );
            cb.write_all(req.as_bytes()).unwrap();
            let mut resp_buf = String::new();
            let _ = cb.read_to_string(&mut resp_buf);
            assert!(resp_buf.contains("Content-Security-Policy: default-src 'none'"));
            assert!(resp_buf.contains("&lt;Host&gt;"));
            assert!(resp_buf.contains("Admin &amp; Dev"));
            assert!(!resp_buf.contains("<Host>"));
            assert!(!resp_buf.contains("bsb_real_secret_token"));

            let res = rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
            assert_eq!(res.token, "bsb_real_secret_token");
            assert_eq!(res.username, "<Host>");
            assert_eq!(res.role_label, "Admin & Dev");
            srv_handle.join().unwrap();
        }
    }
}
