//! Seed filter conditions, presets, metrics, and search progress types shared
//! by the CLI, GUI viewer, and exact vanilla seed search.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};

use serde::{Deserialize, Serialize};

use crate::biome::{BiomeCategory, BiomeId};
use crate::structures::{StructureKind, StructurePlacement};

/// Compute backend for seed searching (exact Vanilla 26.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchBackend {
    /// Automatically use Vulkan GPU compute when a hardware GPU is present (and compatible
    /// with the active profile), falling back seamlessly to multi-threaded CPU on headless servers.
    #[default]
    Auto,
    /// Force multi-threaded exact CPU search (`mc-worldgen`). Works everywhere with no GPU.
    Cpu,
    /// Force Vulkan Compute GPU Stage-1 screener + exact CPU Stage-2 verifier.
    Gpu,
}

impl SearchBackend {
    pub const ALL: [SearchBackend; 3] = [Self::Auto, Self::Gpu, Self::Cpu];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Cpu => "cpu",
            Self::Gpu => "gpu",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Cpu => "CPU",
            Self::Gpu => "GPU (Vulkan)",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "cpu" => Ok(Self::Cpu),
            "gpu" | "vulkan" | "vk" => Ok(Self::Gpu),
            other => Err(format!(
                "unknown search backend '{other}' (expected `auto`, `cpu`, or `gpu`)"
            )),
        }
    }
}

/// Metadata describing an available hardware GPU compute adapter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuDeviceInfo {
    pub name: String,
    pub backend: String,
    pub device_type: String,
    pub driver: String,
}

/// One filter condition in a Cubiomes-style filter pipeline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FilterCondition {
    /// Center point `(0, 0)` (and optional `center_radius`) must be one of these biomes.
    CenterBiomeAllow {
        biomes: Vec<BiomeId>,
        #[serde(default)]
        radius: i32,
    },
    /// Center point `(0, 0)` (and optional `radius`) must NOT be any of these biomes or categories.
    CenterBiomeDeny {
        #[serde(default)]
        biomes: Vec<BiomeId>,
        #[serde(default)]
        categories: Vec<BiomeCategory>,
        #[serde(default)]
        radius: i32,
    },
    /// Percentage (`0.0..=100.0`) of matching biomes/categories inside the evaluation radius.
    BiomeCoverage {
        #[serde(default)]
        biomes: Vec<BiomeId>,
        #[serde(default)]
        categories: Vec<BiomeCategory>,
        /// Minimum percentage (`0.0..=100.0`). `None` = no lower bound.
        min_pct: Option<f32>,
        /// Maximum percentage (`0.0..=100.0`). `None` = no upper bound.
        max_pct: Option<f32>,
    },
    /// Require at least `min_count` instances of `structure` within `max_radius` blocks of `(0, 0)`.
    RequireStructure {
        structure: StructureKind,
        max_radius: i32,
        #[serde(default = "default_one")]
        min_count: usize,
    },
    /// Require at least `min_distinct` distinct non-ocean biomes inside the search radius.
    MinBiomeDiversity { min_distinct: usize },
    /// Require mean inland surface height within `[min_y, max_y]`.
    ElevationBounds {
        min_mean_y: Option<f32>,
        max_mean_y: Option<f32>,
    },
    /// Dense perimeter scatter check along `±(radius - 2)` every `step` blocks: rejects seeds
    /// with too many poor-start biomes (oceans, snowy biomes, desert, badlands, mushroom, mangrove)
    /// or consecutive bad runs exceeding `max_run`.
    ScatterPerimeter {
        radius: i32,
        #[serde(default = "default_scatter_step")]
        step: i32,
        max_bad_pct: f32,
        max_run: usize,
    },
    /// Require at least `min_fortresses` Nether Fortresses AND `min_bastions` Bastion Remnants
    /// inside the inner `±radius` Nether square (with 1.18+/26.4 mutual exclusion against Basalt Deltas).
    NetherComplexes {
        radius: i32,
        min_fortresses: usize,
        min_bastions: usize,
    },
    /// `0,0` meetup arena check (`7x7` grid across `[-radius..=+radius]`, e.g. `radius = 100`
    /// for `200x200`): bans ocean/mushroom/mangrove/ice-spikes, caps total water/river/beach/swamp %,
    /// and optionally requires scenic mountain coverage at `0,0`.
    CenterArena {
        #[serde(default = "default_arena_radius")]
        radius: i32,
        max_water_pct: f32,
        #[serde(default)]
        min_mountain_pct: Option<f32>,
    },
    /// Dual-ring inner worldborder scatter band (`outer_radius` + `inner_radius` inside the
    /// border): ensures wood + passive-mob-spawning lush biomes along the inner border zone
    /// while capping harsh/ocean/desert/badlands/snowy coverage and consecutive harsh runs.
    BorderInnerBand {
        outer_radius: i32,
        inner_radius: i32,
        #[serde(default = "default_scatter_step")]
        step: i32,
        min_lush_pct: f32,
        max_harsh_pct: f32,
        max_run: usize,
    },
    /// Quadrant-balanced and/or upper-bounded structure check within `±max_radius`:
    /// enforces `min_per_quadrant` in each of NW/NE/SW/SE, `min_total`, and optional `max_total`
    /// (e.g. `max_total: Some(0)` for strict `no_ancients`).
    StructureQuadrants {
        structure: StructureKind,
        max_radius: i32,
        #[serde(default)]
        min_per_quadrant: usize,
        #[serde(default)]
        min_total: usize,
        #[serde(default)]
        max_total: Option<usize>,
    },
}

fn default_one() -> usize {
    1
}

fn default_scatter_step() -> i32 {
    32
}

fn default_arena_radius() -> i32 {
    100
}

impl FilterCondition {
    pub fn summary(&self) -> String {
        match self {
            Self::CenterBiomeAllow { biomes, radius } => {
                let names: Vec<_> = biomes.iter().map(|b| b.short_name()).collect();
                format!("Center r={radius} in [{}]", names.join(", "))
            }
            Self::CenterBiomeDeny {
                biomes,
                categories,
                radius,
            } => {
                let mut parts: Vec<String> = biomes.iter().map(|b| b.short_name().into()).collect();
                parts.extend(categories.iter().map(|c| format!("cat:{}", c.name())));
                format!("Center r={radius} NOT [{}]", parts.join(", "))
            }
            Self::BiomeCoverage {
                biomes,
                categories,
                min_pct,
                max_pct,
            } => {
                let mut parts: Vec<String> = biomes.iter().map(|b| b.short_name().into()).collect();
                parts.extend(categories.iter().map(|c| format!("cat:{}", c.name())));
                let lo = min_pct
                    .map(|v| format!("{v:.1}%"))
                    .unwrap_or_else(|| "0%".into());
                let hi = max_pct
                    .map(|v| format!("{v:.1}%"))
                    .unwrap_or_else(|| "100%".into());
                format!("Coverage [{}] in {lo}..{hi}", parts.join(", "))
            }
            Self::RequireStructure {
                structure,
                max_radius,
                min_count,
            } => {
                format!(
                    "{min_count}x {} within {max_radius}b",
                    structure.display_name()
                )
            }
            Self::MinBiomeDiversity { min_distinct } => {
                format!("At least {min_distinct} distinct land biomes")
            }
            Self::ElevationBounds {
                min_mean_y,
                max_mean_y,
            } => {
                format!(
                    "Mean Y in {}..{}",
                    min_mean_y
                        .map(|v| format!("{v:.0}"))
                        .unwrap_or_else(|| "-".into()),
                    max_mean_y
                        .map(|v| format!("{v:.0}"))
                        .unwrap_or_else(|| "-".into())
                )
            }
            Self::ScatterPerimeter {
                radius,
                max_bad_pct,
                max_run,
                ..
            } => {
                format!("Perimeter ±{radius}b bad ≤{max_bad_pct:.0}% (run ≤{max_run})")
            }
            Self::NetherComplexes {
                radius,
                min_fortresses,
                min_bastions,
            } => {
                format!("Nether ±{radius}b: ≥{min_fortresses} Fort, ≥{min_bastions} Bastion")
            }
            Self::CenterArena {
                radius,
                max_water_pct,
                min_mountain_pct,
            } => {
                if let Some(m) = min_mountain_pct {
                    format!(
                        "0,0 Arena ±{radius}b: water ≤{max_water_pct:.0}%, mountain ≥{m:.0}%"
                    )
                } else {
                    format!("0,0 Arena ±{radius}b: 0 ocean, water ≤{max_water_pct:.0}%")
                }
            }
            Self::BorderInnerBand {
                outer_radius,
                inner_radius,
                min_lush_pct,
                max_harsh_pct,
                max_run,
                ..
            } => {
                format!(
                    "Inner border band {inner_radius}..{outer_radius}b: lush ≥{min_lush_pct:.0}%, harsh ≤{max_harsh_pct:.0}% (run ≤{max_run})"
                )
            }
            Self::StructureQuadrants {
                structure,
                max_radius,
                min_per_quadrant,
                min_total,
                max_total,
            } => {
                let cap = max_total
                    .map(|m| format!(", max {m}"))
                    .unwrap_or_default();
                format!(
                    "{} ±{max_radius}b: ≥{min_per_quadrant}/quad, ≥{min_total} total{cap}",
                    structure.display_name()
                )
            }
        }
    }
}

/// Built-in 1-click filter presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterPreset {
    AutoUhc,
    TournamentUhc,
    OpenArena,
    BalancedSurvival,
    StructureRich,
    AlpinePeaks,
    Any,
}

impl FilterPreset {
    pub const ALL: [FilterPreset; 7] = [
        Self::AutoUhc,
        Self::TournamentUhc,
        Self::OpenArena,
        Self::BalancedSurvival,
        Self::StructureRich,
        Self::AlpinePeaks,
        Self::Any,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::AutoUhc => "auto_uhc",
            Self::TournamentUhc => "uhc_tournament",
            Self::OpenArena => "open_arena",
            Self::BalancedSurvival => "balanced_survival",
            Self::StructureRich => "structure_rich",
            Self::AlpinePeaks => "alpine_peaks",
            Self::Any => "any",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::AutoUhc => "Auto-UHC (Playable Center + Low Ocean)",
            Self::TournamentUhc => "Tournament UHC (4000x4000 · Scatter + 12 Vil + Nether)",
            Self::OpenArena => "Open PvP Arena (Flat Plains/Savanna/Desert)",
            Self::BalancedSurvival => "Balanced Survival (Diverse + Village)",
            Self::StructureRich => "Structure-Rich Start",
            Self::AlpinePeaks => "Alpine Peaks & Cherry Grove",
            Self::Any => "No Filter (Any Seed)",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "auto_uhc" | "uhc" => Some(Self::AutoUhc),
            "uhc_tournament" | "tournament_uhc" | "uhc_bank" | "uhc_strict" => {
                Some(Self::TournamentUhc)
            }
            "open_arena" | "arena" | "pvp" | "flat_pvp" => Some(Self::OpenArena),
            "balanced_survival" | "survival" | "smp" => Some(Self::BalancedSurvival),
            "structure_rich" | "structures" => Some(Self::StructureRich),
            "alpine_peaks" | "mountains" | "peaks" => Some(Self::AlpinePeaks),
            "any" | "none" => Some(Self::Any),
            _ => None,
        }
    }

    pub fn build_filter(self, radius: i32) -> SeedFilter {
        let mut f = SeedFilter {
            radius: radius.max(128),
            sample_step: default_step_for_radius(radius.max(128)),
            conditions: Vec::new(),
        };
        match self {
            Self::AutoUhc => {
                f.conditions = vec![
                    FilterCondition::CenterBiomeAllow {
                        biomes: vec![
                            BiomeId::Plains,
                            BiomeId::SunflowerPlains,
                            BiomeId::Savanna,
                            BiomeId::Desert,
                            BiomeId::Forest,
                            BiomeId::BirchForest,
                            BiomeId::FlowerForest,
                            BiomeId::Meadow,
                        ],
                        radius: 96,
                    },
                    FilterCondition::BiomeCoverage {
                        biomes: vec![],
                        categories: vec![BiomeCategory::Ocean],
                        min_pct: None,
                        max_pct: Some(12.0),
                    },
                    FilterCondition::BiomeCoverage {
                        biomes: vec![],
                        categories: vec![
                            BiomeCategory::Plains,
                            BiomeCategory::Savanna,
                            BiomeCategory::Desert,
                        ],
                        min_pct: Some(25.0),
                        max_pct: None,
                    },
                    FilterCondition::BiomeCoverage {
                        biomes: vec![],
                        categories: vec![BiomeCategory::Forest, BiomeCategory::Taiga],
                        min_pct: Some(12.0),
                        max_pct: None,
                    },
                    FilterCondition::BiomeCoverage {
                        biomes: vec![],
                        categories: vec![BiomeCategory::Snowy],
                        min_pct: None,
                        max_pct: Some(18.0),
                    },
                    FilterCondition::RequireStructure {
                        structure: StructureKind::Village,
                        max_radius: (radius * 2 / 3).max(400),
                        min_count: 1,
                    },
                ];
            }
            Self::TournamentUhc => {
                let r = radius.max(2000);
                f.radius = r;
                f.sample_step = 64;
                f.conditions = vec![
                    FilterCondition::CenterBiomeDeny {
                        biomes: vec![
                            BiomeId::MangroveSwamp,
                            BiomeId::SnowySlopes,
                        ],
                        categories: vec![
                            BiomeCategory::Ocean,
                            BiomeCategory::River,
                            BiomeCategory::Beach,
                            BiomeCategory::Mushroom,
                        ],
                        radius: 64,
                    },
                    FilterCondition::ScatterPerimeter {
                        radius: r,
                        step: 32,
                        max_bad_pct: 10.0,
                        max_run: 3,
                    },
                    FilterCondition::RequireStructure {
                        structure: StructureKind::Village,
                        max_radius: r,
                        min_count: 12,
                    },
                    FilterCondition::BiomeCoverage {
                        biomes: vec![],
                        categories: vec![BiomeCategory::Ocean],
                        min_pct: None,
                        max_pct: Some(15.0),
                    },
                    FilterCondition::BiomeCoverage {
                        biomes: vec![BiomeId::Desert],
                        categories: vec![],
                        min_pct: None,
                        max_pct: Some(8.0),
                    },
                    FilterCondition::BiomeCoverage {
                        biomes: vec![
                            BiomeId::SnowyPlains,
                            BiomeId::SnowyTaiga,
                            BiomeId::SnowyBeach,
                            BiomeId::FrozenRiver,
                            BiomeId::FrozenOcean,
                            BiomeId::DeepFrozenOcean,
                            BiomeId::SnowySlopes,
                        ],
                        categories: vec![],
                        min_pct: None,
                        max_pct: Some(8.0),
                    },
                    FilterCondition::BiomeCoverage {
                        biomes: vec![],
                        categories: vec![BiomeCategory::Badlands],
                        min_pct: None,
                        max_pct: Some(5.0),
                    },
                    FilterCondition::NetherComplexes {
                        radius: (r / 2).max(1000),
                        min_fortresses: 5,
                        min_bastions: 5,
                    },
                ];
            }
            Self::OpenArena => {
                f.conditions = vec![
                    FilterCondition::CenterBiomeAllow {
                        biomes: vec![
                            BiomeId::Plains,
                            BiomeId::SunflowerPlains,
                            BiomeId::Savanna,
                            BiomeId::Desert,
                        ],
                        radius: 128,
                    },
                    FilterCondition::BiomeCoverage {
                        biomes: vec![],
                        categories: vec![BiomeCategory::Ocean],
                        min_pct: None,
                        max_pct: Some(6.0),
                    },
                    FilterCondition::BiomeCoverage {
                        biomes: vec![],
                        categories: vec![
                            BiomeCategory::Plains,
                            BiomeCategory::Savanna,
                            BiomeCategory::Desert,
                        ],
                        min_pct: Some(45.0),
                        max_pct: None,
                    },
                    FilterCondition::BiomeCoverage {
                        biomes: vec![],
                        categories: vec![BiomeCategory::Mountain],
                        min_pct: None,
                        max_pct: Some(12.0),
                    },
                ];
            }
            Self::BalancedSurvival => {
                f.conditions = vec![
                    FilterCondition::CenterBiomeDeny {
                        biomes: vec![],
                        categories: vec![BiomeCategory::Ocean, BiomeCategory::River],
                        radius: 64,
                    },
                    FilterCondition::BiomeCoverage {
                        biomes: vec![],
                        categories: vec![BiomeCategory::Ocean],
                        min_pct: None,
                        max_pct: Some(30.0),
                    },
                    FilterCondition::MinBiomeDiversity { min_distinct: 8 },
                    FilterCondition::RequireStructure {
                        structure: StructureKind::Village,
                        max_radius: 600,
                        min_count: 1,
                    },
                    FilterCondition::RequireStructure {
                        structure: StructureKind::RuinedPortal,
                        max_radius: 700,
                        min_count: 1,
                    },
                ];
            }
            Self::StructureRich => {
                f.conditions = vec![
                    FilterCondition::CenterBiomeDeny {
                        biomes: vec![],
                        categories: vec![BiomeCategory::Ocean],
                        radius: 64,
                    },
                    FilterCondition::RequireStructure {
                        structure: StructureKind::Village,
                        max_radius: 500,
                        min_count: 1,
                    },
                    FilterCondition::RequireStructure {
                        structure: StructureKind::RuinedPortal,
                        max_radius: 500,
                        min_count: 1,
                    },
                    FilterCondition::RequireStructure {
                        structure: StructureKind::PillagerOutpost,
                        max_radius: 750,
                        min_count: 1,
                    },
                ];
            }
            Self::AlpinePeaks => {
                f.conditions = vec![
                    FilterCondition::CenterBiomeDeny {
                        biomes: vec![],
                        categories: vec![BiomeCategory::Ocean],
                        radius: 64,
                    },
                    FilterCondition::BiomeCoverage {
                        biomes: vec![
                            BiomeId::JaggedPeaks,
                            BiomeId::FrozenPeaks,
                            BiomeId::StonyPeaks,
                            BiomeId::SnowySlopes,
                        ],
                        categories: vec![],
                        min_pct: Some(6.0),
                        max_pct: None,
                    },
                    FilterCondition::BiomeCoverage {
                        biomes: vec![BiomeId::CherryGrove, BiomeId::Meadow],
                        categories: vec![],
                        min_pct: Some(2.0),
                        max_pct: None,
                    },
                ];
            }
            Self::Any => {}
        }
        f
    }
}

pub fn default_step_for_radius(radius: i32) -> i32 {
    if radius <= 512 {
        32
    } else if radius <= 1536 {
        48
    } else {
        64
    }
}

/// Complete seed filter specification (JSON serializable for CLI & AI agents).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SeedFilter {
    /// Square half-extent in blocks (`[-radius..=+radius]` on X and Z).
    pub radius: i32,
    /// Grid sampling stride in blocks for coverage statistics (e.g. `32` or `64`).
    #[serde(default = "default_sample_step")]
    pub sample_step: i32,
    pub conditions: Vec<FilterCondition>,
}

fn default_sample_step() -> i32 {
    48
}

impl Default for SeedFilter {
    fn default() -> Self {
        FilterPreset::AutoUhc.build_filter(1500)
    }
}

/// Per-biome share inside an evaluated radius.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BiomeCountEntry {
    pub biome: BiomeId,
    pub name: String,
    pub percent: f32,
    pub samples: u32,
}

/// Comprehensive evaluated metrics for a single seed within `±radius`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SeedMetrics {
    pub seed: i64,
    pub radius: i32,
    pub origin_biome: BiomeId,
    pub spawn_point: (i32, i32, i32),
    pub ocean_pct: f32,
    pub river_pct: f32,
    pub open_land_pct: f32,
    pub forest_pct: f32,
    pub mountain_pct: f32,
    pub snowy_pct: f32,
    pub distinct_land_biomes: usize,
    pub mean_land_y: f32,
    pub max_surface_y: f32,
    pub quality_score: f32,
    pub top_biomes: Vec<BiomeCountEntry>,
    pub structures: Vec<StructurePlacement>,
}

/// One search match returned by the vanilla seed search.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SeedMatch {
    pub seed: i64,
    pub score: f32,
    pub metrics: SeedMetrics,
}

/// Shared progress & cancellation handle for live GUI / CLI searches.
#[derive(Default)]
pub struct SearchProgress {
    pub evaluated: AtomicU64,
    pub matched: AtomicU64,
    pub cancel: AtomicBool,
}

impl SearchProgress {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
}

/// Final search statistics.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchStats {
    pub evaluated: u64,
    pub matched: usize,
    pub elapsed_ms: f64,
    pub seeds_per_sec: f64,
    #[serde(default)]
    pub backend_used: String,
    pub matches: Vec<SeedMatch>,
}
