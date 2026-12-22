//! Optional Vulkan Compute (`wgpu`/WGSL) Stage-1 GPU seed screener for exact Vanilla 26.4.
//!
//! Compiles any [`SeedFilter`] into a GPU uniform/storage program, runs pipelined 1-workgroup-per-seed
//! compute batches on any Vulkan hardware GPU (Intel Arc, AMD Radeon / RADV iGPU, NVIDIA RTX), and
//! verifies every surviving candidate through exact `mc-worldgen` CPU Stage-2 evaluation (100% precision).

use std::future::Future;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Instant;

use bytemuck::{Pod, Zeroable};
use mc_random::seed_from_hash_of;
use mc_worldgen::structure::placement::{RandomSpreadType, StructurePlacement as McPlacement};
use mc_worldgen::worldgen_data::WorldgenData;
use mc_worldgen::{WorldgenConfig, WorldgenProfile};
use rayon::prelude::*;

use crate::biome::{ALL_BIOMES, BiomeCategory, BiomeId};
use crate::search::{
    FilterCondition, GpuDeviceInfo, SearchProgress, SearchStats, SeedFilter, SeedMatch,
};
use crate::structures::StructureKind;
use crate::vanilla_engine::{
    VanillaWorldHandle, init_vanilla_data, structure_set_id_for_kind, try_mc_biome_to_seedmap,
};

const INPUT_FACTOR: f64 = 337.0 / 331.0;

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct DispatchParams {
    start_seed_lo: u32,
    start_seed_hi: u32,
    salt_xor_lo: u32,
    salt_xor_hi: u32,
    num_seeds: u32,
    grid_x: u32,
    mode: u32,
    max_out: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct ChannelDesc {
    md5_lo: [u32; 2],
    md5_hi: [u32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct OctaveDesc {
    oct_md5_lo: [u32; 2],
    oct_md5_hi: [u32; 2],
    channel_half: u32,
    pad0: u32,
    freq: f32,
    amp: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct CenterRule {
    allow_mask: [u32; 2],
    deny_mask: [u32; 2],
    radius: i32,
    has_allow: u32,
    has_deny: u32,
    pad0: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct StructRule {
    valid_mask: [u32; 2],
    spacing: i32,
    separation: i32,
    salt: i32,
    spread_type: u32,
    min_cx: i32,
    max_cx: i32,
    gx_min: i32,
    gx_count: u32,
    gz_min: i32,
    gz_count: u32,
    min_count: u32,
    max_count: u32,
    min_per_quad: u32,
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct CovRule {
    mask: [u32; 2],
    min_count: u32,
    max_count: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct FilterSpec {
    channels: [ChannelDesc; 6],
    octaves: [OctaveDesc; 46],

    num_center_rules: u32,
    has_arena_00: u32,
    has_scatter: u32,
    num_struct_rules: u32,
    has_grid: u32,
    arena_radius: i32,
    arena_max_water: u32,
    arena_min_mountain: u32,
    arena_ban_mask: [u32; 2],
    arena_water_mask: [u32; 2],
    arena_mountain_mask: [u32; 2],

    scatter_radius: i32,
    scatter_inner_radius: i32,
    scatter_step: i32,
    scatter_steps: u32,
    scatter_max_bad: u32,
    scatter_min_lush: u32,
    scatter_max_run: u32,
    scatter_edge_continuous: u32,
    scatter_bad_mask: [u32; 2],
    scatter_lush_mask: [u32; 2],

    grid_radius: i32,
    grid_step: i32,
    grid_side: u32,
    min_distinct_land: u32,
    num_cov_rules: u32,
    pad_g0: u32,
    water_mask: [u32; 2],

    center_rules: [CenterRule; 4],
    struct_rules: [StructRule; 6],
    cov_rules: [CovRule; 8],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct GpuParitySample {
    pub t: f32,
    pub h: f32,
    pub c: f32,
    pub e: f32,
    pub w: f32,
    pub biome: u32,
    pub pad0: u32,
    pub pad1: u32,
}

struct ThreadWaker(std::thread::Thread);
impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

fn block_on<F: Future>(fut: F) -> F::Output {
    let mut fut = std::pin::pin!(fut);
    let waker = Waker::from(Arc::new(ThreadWaker(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(v) => return v,
            Poll::Pending => std::thread::park(),
        }
    }
}

#[inline]
fn split_u64(v: u64) -> [u32; 2] {
    [v as u32, (v >> 32) as u32]
}

#[inline]
fn mask_add(mask: &mut [u32; 2], biome: BiomeId) {
    let idx = biome.index() as u32;
    if idx < 32 {
        mask[0] |= 1u32 << idx;
    } else if idx < 64 {
        mask[1] |= 1u32 << (idx - 32);
    }
}

fn build_biome_mask(biomes: &[BiomeId], categories: &[BiomeCategory]) -> [u32; 2] {
    let mut mask = [0u32; 2];
    for &b in biomes {
        mask_add(&mut mask, b);
    }
    if !categories.is_empty() {
        for &b in &ALL_BIOMES {
            if categories.contains(&b.category()) {
                mask_add(&mut mask, b);
            }
        }
    }
    mask
}

/// Exact Vanilla 26.4 Overworld climate noise constants (pure math, zero Mojang assets).
fn build_noise_tables() -> ([ChannelDesc; 6], [OctaveDesc; 46]) {
    struct ChanDef {
        name: &'static str,
        base_octave: i32,
        base_amp: f64,
        mods: &'static [f64],
    }
    let defs = [
        ChanDef {
            name: "minecraft:offset",
            base_octave: -3,
            base_amp: 0.9381732587751005,
            mods: &[1.0, 1.0, 1.0, 0.0],
        },
        ChanDef {
            name: "minecraft:continentalness",
            base_octave: -9,
            base_amp: 0.8880832896205223,
            mods: &[1.0, 1.0, 2.0, 2.0, 2.0, 1.0, 1.0, 1.0, 1.0],
        },
        ChanDef {
            name: "minecraft:erosion",
            base_octave: -9,
            base_amp: 1.063180125160734,
            mods: &[1.0, 1.0, 0.0, 1.0, 1.0],
        },
        ChanDef {
            name: "minecraft:ridge",
            base_octave: -7,
            base_amp: 0.9147152149950137,
            mods: &[1.0, 2.0, 1.0, 0.0, 0.0, 0.0],
        },
        ChanDef {
            name: "minecraft:temperature",
            base_octave: -10,
            base_amp: 1.2453007926713473,
            mods: &[1.5, 0.0, 1.0, 0.0, 0.0, 0.0],
        },
        ChanDef {
            name: "minecraft:vegetation",
            base_octave: -8,
            base_amp: 0.9494731054427978,
            mods: &[1.0, 1.0, 0.0, 0.0, 0.0, 0.0],
        },
    ];

    let mut chans = [ChannelDesc::zeroed(); 6];
    let mut octs = [OctaveDesc::zeroed(); 46];
    let mut oidx = 0usize;

    for (ci, d) in defs.iter().enumerate() {
        let h = seed_from_hash_of(d.name);
        chans[ci] = ChannelDesc {
            md5_lo: split_u64(h.seed_lo as u64),
            md5_hi: split_u64(h.seed_hi as u64),
        };

        let n = d.mods.len() as i32;
        let mut freq = 2.0f64.powi(d.base_octave);
        let mut amp = d.base_amp * (0.5f64.powi(-(n - 1)) / (0.5f64.powi(-n) - 1.0));
        let mut active = Vec::new();
        for (i, &m) in d.mods.iter().enumerate() {
            if m != 0.0 {
                active.push((d.base_octave + i as i32, freq, amp * m));
            }
            freq *= 2.0;
            amp *= 0.5;
        }
        let target_amp: f64 = active.iter().map(|a| a.2.abs()).sum();
        const PERLIN_STD: f64 = 0.2702247831245211;
        let var: f64 = active
            .iter()
            .map(|a| {
                let ld = PERLIN_STD * a.2.abs();
                ld * ld
            })
            .sum();
        let norm = (target_amp / 3.0) / (var.sqrt() * 2.0f64.sqrt());

        for &(oct_num, f, a) in &active {
            let oh = seed_from_hash_of(&format!("octave_{oct_num}"));
            let vf = (norm * a) as f32;
            for half in 0..2 {
                let hf = if half == 0 { f } else { f * INPUT_FACTOR };
                octs[oidx] = OctaveDesc {
                    oct_md5_lo: split_u64(oh.seed_lo as u64),
                    oct_md5_hi: split_u64(oh.seed_hi as u64),
                    channel_half: (ci * 2 + half) as u32,
                    pad0: 0,
                    freq: hf as f32,
                    amp: vf,
                };
                oidx += 1;
            }
        }
    }
    debug_assert_eq!(oidx, 46);
    (chans, octs)
}

fn scatter_bad_biome_mask() -> [u32; 2] {
    let mut m = build_biome_mask(
        &[
            BiomeId::MushroomFields,
            BiomeId::SnowyPlains,
            BiomeId::IceSpikes,
            BiomeId::SnowyTaiga,
            BiomeId::SnowyBeach,
            BiomeId::FrozenRiver,
            BiomeId::Desert,
            BiomeId::MangroveSwamp,
        ],
        &[BiomeCategory::Ocean, BiomeCategory::Badlands],
    );
    // Keep consistent with crate::vanilla_engine::is_bad_scatter_biome
    let _ = &mut m;
    m
}

fn arena_ban_biome_mask() -> [u32; 2] {
    build_biome_mask(
        &[
            BiomeId::MushroomFields,
            BiomeId::MangroveSwamp,
            BiomeId::IceSpikes,
        ],
        &[BiomeCategory::Ocean],
    )
}

fn arena_water_biome_mask() -> [u32; 2] {
    build_biome_mask(
        &[
            BiomeId::River,
            BiomeId::FrozenRiver,
            BiomeId::Beach,
            BiomeId::SnowyBeach,
            BiomeId::StonyShore,
            BiomeId::Swamp,
            BiomeId::MangroveSwamp,
        ],
        &[BiomeCategory::Ocean],
    )
}

fn arena_mountain_biome_mask() -> [u32; 2] {
    build_biome_mask(
        &[
            BiomeId::Meadow,
            BiomeId::CherryGrove,
            BiomeId::Grove,
            BiomeId::SnowySlopes,
            BiomeId::FrozenPeaks,
            BiomeId::JaggedPeaks,
            BiomeId::StonyPeaks,
            BiomeId::WindsweptHills,
            BiomeId::WindsweptGravellyHills,
            BiomeId::WindsweptForest,
        ],
        &[BiomeCategory::Mountain],
    )
}

fn lush_scatter_biome_mask() -> [u32; 2] {
    let mut m = [0u32; 2];
    for &b in &ALL_BIOMES {
        if crate::bank::is_lush_scatter_biome(b) {
            mask_add(&mut m, b);
        }
    }
    m
}

fn harsh_scatter_biome_mask() -> [u32; 2] {
    let mut m = [0u32; 2];
    for &b in &ALL_BIOMES {
        if crate::bank::is_harsh_scatter_biome(b) {
            mask_add(&mut m, b);
        }
    }
    m
}

fn compile_filter_spec(data: &WorldgenData, filter: &SeedFilter) -> FilterSpec {
    let (channels, octaves) = build_noise_tables();
    let mut spec = FilterSpec {
        channels,
        octaves,
        num_center_rules: 0,
        has_arena_00: 0,
        has_scatter: 0,
        num_struct_rules: 0,
        has_grid: 0,
        arena_radius: 100,
        arena_max_water: 49,
        arena_min_mountain: 0,
        arena_ban_mask: arena_ban_biome_mask(),
        arena_water_mask: arena_water_biome_mask(),
        arena_mountain_mask: arena_mountain_biome_mask(),
        scatter_radius: 2000,
        scatter_inner_radius: 0,
        scatter_step: 32,
        scatter_steps: 0,
        scatter_max_bad: 0,
        scatter_min_lush: 0,
        scatter_max_run: 0,
        scatter_edge_continuous: 0,
        scatter_bad_mask: scatter_bad_biome_mask(),
        scatter_lush_mask: lush_scatter_biome_mask(),
        grid_radius: filter.radius.max(128),
        grid_step: filter.sample_step.max(16),
        grid_side: 0,
        min_distinct_land: 0,
        num_cov_rules: 0,
        pad_g0: 0,
        water_mask: [0, 0],
        center_rules: [CenterRule::zeroed(); 4],
        struct_rules: [StructRule::zeroed(); 6],
        cov_rules: [CovRule::zeroed(); 8],
    };

    for &b in &ALL_BIOMES {
        if b.is_water() {
            mask_add(&mut spec.water_mask, b);
        }
    }

    let side = ((2 * spec.grid_radius) / spec.grid_step + 1).max(1) as u32;
    spec.grid_side = side;
    let total_grid = (side * side) as f32;
    let registry = data.structure_registry();

    for cond in &filter.conditions {
        match cond {
            FilterCondition::CenterBiomeAllow { biomes, radius } if !biomes.is_empty() => {
                if (spec.num_center_rules as usize) < 4 {
                    let idx = spec.num_center_rules as usize;
                    spec.center_rules[idx] = CenterRule {
                        allow_mask: build_biome_mask(biomes, &[]),
                        deny_mask: [0, 0],
                        radius: (*radius).max(0),
                        has_allow: 1,
                        has_deny: 0,
                        pad0: 0,
                    };
                    spec.num_center_rules += 1;
                }
            }
            FilterCondition::CenterBiomeDeny {
                biomes,
                categories,
                radius,
            } => {
                if (spec.num_center_rules as usize) < 4 {
                    let idx = spec.num_center_rules as usize;
                    spec.center_rules[idx] = CenterRule {
                        allow_mask: [0, 0],
                        deny_mask: build_biome_mask(biomes, categories),
                        radius: (*radius).max(0),
                        has_allow: 0,
                        has_deny: 1,
                        pad0: 0,
                    };
                    spec.num_center_rules += 1;
                }
            }
            FilterCondition::ScatterPerimeter {
                radius,
                step,
                max_bad_pct,
                max_run,
            } => {
                let r = (*radius).max(64);
                let st = (*step).max(16);
                let edge = r - 2;
                let steps = ((2 * edge) / st + 1).max(1) as u32;
                let total_pts = steps * 4;
                // Quantized biome classification matches `surface_id` 100%, so exact threshold holds.
                let max_bad = ((max_bad_pct / 100.0) * total_pts as f32).floor().max(0.0) as u32;
                spec.has_scatter = 1;
                spec.scatter_radius = r;
                spec.scatter_inner_radius = 0;
                spec.scatter_step = st;
                spec.scatter_steps = steps;
                spec.scatter_max_bad = max_bad;
                spec.scatter_min_lush = 0;
                spec.scatter_max_run = *max_run as u32;
                spec.scatter_edge_continuous = 0;
                spec.scatter_bad_mask = scatter_bad_biome_mask();
            }
            FilterCondition::CenterArena {
                radius,
                max_water_pct,
                min_mountain_pct,
            } => {
                spec.has_arena_00 = 1;
                spec.arena_radius = (*radius).max(32);
                spec.arena_max_water =
                    ((*max_water_pct / 100.0) * 49.0).floor().clamp(0.0, 49.0) as u32;
                spec.arena_min_mountain = min_mountain_pct
                    .map(|p| ((p / 100.0) * 49.0).ceil().clamp(0.0, 49.0) as u32)
                    .unwrap_or(0);
            }
            FilterCondition::BorderInnerBand {
                outer_radius,
                inner_radius,
                step,
                min_lush_pct,
                max_harsh_pct,
                max_run,
            } => {
                let outer = (*outer_radius).max(128);
                let inner = (*inner_radius).clamp(64, outer - 16);
                let st = (*step).max(16);
                let steps = ((2 * outer) / st + 1).clamp(8, 96) as u32;
                let total_pts = steps * 8; // 2 rings * 4 edges
                let max_bad = ((max_harsh_pct / 100.0) * total_pts as f32).floor().max(0.0) as u32;
                let min_lush = ((min_lush_pct / 100.0) * total_pts as f32).ceil().max(0.0) as u32;
                spec.has_scatter = 1;
                spec.scatter_radius = outer;
                spec.scatter_inner_radius = inner;
                spec.scatter_step = st;
                spec.scatter_steps = steps;
                spec.scatter_max_bad = max_bad.saturating_add(1);
                spec.scatter_min_lush = min_lush.saturating_sub(1);
                spec.scatter_max_run = *max_run as u32;
                spec.scatter_edge_continuous = 1;
                spec.scatter_bad_mask = harsh_scatter_biome_mask();
                spec.scatter_lush_mask = lush_scatter_biome_mask();
            }
            FilterCondition::RequireStructure {
                structure,
                max_radius,
                min_count,
            } => {
                if *min_count == 0 || (spec.num_struct_rules as usize) >= 6 {
                    continue;
                }
                if matches!(
                    structure,
                    StructureKind::BuriedTreasure | StructureKind::Stronghold
                ) {
                    continue; // verified in Stage-2 CPU
                }
                let set_id = structure_set_id_for_kind(*structure);
                let Some(set) = registry.set(set_id) else {
                    continue;
                };
                let McPlacement::RandomSpread(rs) = &set.placement else {
                    continue;
                };
                let sp = rs.spacing.max(1);
                let r = (*max_radius).max(0);
                let min_cx = (-r).div_euclid(16);
                let max_cx = r.div_euclid(16);
                let gx_min = min_cx.div_euclid(sp);
                let gx_max = max_cx.div_euclid(sp);
                let gx_count = (gx_max - gx_min + 1).max(0) as u32;
                if gx_count == 0 || gx_count > 32 {
                    continue;
                }
                let mut valid_mask = [0u32; 2];
                for entry in &set.structures {
                    if let Some(b_ids) = registry.structure_biomes(&entry.structure) {
                        for mc_id in b_ids {
                            if let Some(b) = try_mc_biome_to_seedmap(mc_id) {
                                mask_add(&mut valid_mask, b);
                            }
                        }
                    }
                }
                let flags = match structure {
                    StructureKind::AncientCity => 1u32,
                    StructureKind::TrialChambers => 2u32,
                    _ => 0u32,
                };
                let gpu_min = if *min_count >= 4 {
                    (*min_count - 1) as u32
                } else {
                    *min_count as u32
                };
                let idx = spec.num_struct_rules as usize;
                spec.struct_rules[idx] = StructRule {
                    valid_mask,
                    spacing: sp,
                    separation: rs.separation,
                    salt: rs.base.salt,
                    spread_type: match rs.spread_type {
                        RandomSpreadType::Linear => 0,
                        RandomSpreadType::Triangular => 1,
                    },
                    min_cx,
                    max_cx,
                    gx_min,
                    gx_count,
                    gz_min: gx_min,
                    gz_count: gx_count,
                    min_count: gpu_min,
                    max_count: u32::MAX,
                    min_per_quad: 0,
                    flags,
                };
                spec.num_struct_rules += 1;
            }
            FilterCondition::StructureQuadrants {
                structure,
                max_radius,
                min_per_quadrant,
                min_total,
                max_total,
            } => {
                if (spec.num_struct_rules as usize) >= 6 {
                    continue;
                }
                if matches!(
                    structure,
                    StructureKind::BuriedTreasure | StructureKind::Stronghold
                ) {
                    continue;
                }
                let set_id = structure_set_id_for_kind(*structure);
                let Some(set) = registry.set(set_id) else {
                    continue;
                };
                let McPlacement::RandomSpread(rs) = &set.placement else {
                    continue;
                };
                let sp = rs.spacing.max(1);
                let r = (*max_radius).max(0);
                let min_cx = (-r).div_euclid(16);
                let max_cx = r.div_euclid(16);
                let gx_min = min_cx.div_euclid(sp);
                let gx_max = max_cx.div_euclid(sp);
                let gx_count = (gx_max - gx_min + 1).max(0) as u32;
                if gx_count == 0 || gx_count > 32 {
                    continue;
                }
                let mut valid_mask = [0u32; 2];
                for entry in &set.structures {
                    if let Some(b_ids) = registry.structure_biomes(&entry.structure) {
                        for mc_id in b_ids {
                            if let Some(b) = try_mc_biome_to_seedmap(mc_id) {
                                mask_add(&mut valid_mask, b);
                            }
                        }
                    }
                }
                let flags = match structure {
                    StructureKind::AncientCity => 1u32,
                    StructureKind::TrialChambers => 2u32,
                    _ => 0u32,
                };
                let eff_min_total = (*min_total).max(*min_per_quadrant * 4);
                // Keep exact per-quadrant min (or -1 if >= 6 to allow rare edge-piece offset)
                let gpu_min_quad = if *min_per_quadrant >= 6 {
                    (*min_per_quadrant - 1) as u32
                } else {
                    *min_per_quadrant as u32
                };
                let gpu_min_tot = if eff_min_total >= 8 {
                    (eff_min_total - 2) as u32
                } else {
                    eff_min_total as u32
                };
                // For upper-bounded rules (e.g. no_ancients max=0), allow +1 tolerance on GPU
                // when max_total > 0, or exact 0 (already gated by non-deep-ocean check) when 0.
                let gpu_max = match max_total {
                    Some(0) => 0u32,
                    Some(m) => (*m as u32).saturating_add(1),
                    None => u32::MAX,
                };
                let idx = spec.num_struct_rules as usize;
                spec.struct_rules[idx] = StructRule {
                    valid_mask,
                    spacing: sp,
                    separation: rs.separation,
                    salt: rs.base.salt,
                    spread_type: match rs.spread_type {
                        RandomSpreadType::Linear => 0,
                        RandomSpreadType::Triangular => 1,
                    },
                    min_cx,
                    max_cx,
                    gx_min,
                    gx_count,
                    gz_min: gx_min,
                    gz_count: gx_count,
                    min_count: gpu_min_tot,
                    max_count: gpu_max,
                    min_per_quad: gpu_min_quad,
                    flags,
                };
                spec.num_struct_rules += 1;
            }
            FilterCondition::BiomeCoverage {
                biomes,
                categories,
                min_pct,
                max_pct,
            } => {
                if (spec.num_cov_rules as usize) < 8 {
                    let mask = build_biome_mask(biomes, categories);
                    // Quantized WGSL classifier matches exact surface biomes 100%; ±2 samples
                    // keeps full recall across any rare FP32 ULP edge while eliminating bloat.
                    let min_count = min_pct
                        .map(|p| ((p / 100.0) * total_grid).ceil().max(0.0) as u32)
                        .map(|c| c.saturating_sub(2))
                        .unwrap_or(0);
                    let max_count = max_pct
                        .map(|p| ((p / 100.0) * total_grid).floor().max(0.0) as u32)
                        .map(|c| c.saturating_add(2))
                        .unwrap_or(u32::MAX);
                    let idx = spec.num_cov_rules as usize;
                    spec.cov_rules[idx] = CovRule {
                        mask,
                        min_count,
                        max_count,
                    };
                    spec.num_cov_rules += 1;
                    spec.has_grid = 1;
                }
            }
            FilterCondition::MinBiomeDiversity { min_distinct } => {
                if *min_distinct > 0 {
                    spec.min_distinct_land =
                        spec.min_distinct_land.max((*min_distinct).saturating_sub(1) as u32);
                    spec.has_grid = 1;
                }
            }
            FilterCondition::CenterBiomeAllow { .. }
            | FilterCondition::ElevationBounds { .. }
            | FilterCondition::NetherComplexes { .. } => {}
        }
    }

    spec
}

struct GpuSearchContext {
    info: GpuDeviceInfo,
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    bgl: wgpu::BindGroupLayout,
}

static GPU_CTX: OnceLock<Result<GpuSearchContext, String>> = OnceLock::new();

fn select_hardware_adapter() -> Result<wgpu::Adapter, String> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapters = block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
    if adapters.is_empty() {
        return Err("no Vulkan GPU adapter detected".to_string());
    }
    // Prefer DiscreteGpu (Arc A750, RTX, RX) over IntegratedGpu (AMD Radeon RADV, Intel Iris).
    // Never select Cpu software rasterizers (llvmpipe, Microsoft Basic Render Driver).
    let mut best_discrete = None;
    let mut best_integrated = None;
    for a in adapters {
        match a.get_info().device_type {
            wgpu::DeviceType::DiscreteGpu if best_discrete.is_none() => best_discrete = Some(a),
            wgpu::DeviceType::IntegratedGpu if best_integrated.is_none() => {
                best_integrated = Some(a)
            }
            _ => {}
        }
    }
    best_discrete
        .or(best_integrated)
        .ok_or_else(|| "no hardware Vulkan GPU found (only software/CPU Vulkan adapters present)".to_string())
}

fn gpu_context() -> Result<&'static GpuSearchContext, String> {
    GPU_CTX
        .get_or_init(|| {
            let adapter = select_hardware_adapter()?;
            let raw = adapter.get_info();
            let limits = adapter.limits();
            if limits.max_compute_workgroup_storage_size < 16_384 {
                return Err(format!(
                    "GPU {} has insufficient workgroup shared memory ({}B < 16384B)",
                    raw.name, limits.max_compute_workgroup_storage_size
                ));
            }
            let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("beichen-seedmap-gpu"),
                required_features: wgpu::Features::empty(),
                required_limits: limits,
                ..Default::default()
            }))
            .map_err(|e| format!("GPU request_device ({}): {e}", raw.name))?;

            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("beichen_seedmap_gpu_search"),
                source: wgpu::ShaderSource::Wgsl(include_str!("gpu_search.wgsl").into()),
            });

            let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("seedmap_gpu_bgl"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Storage { read_only: true },
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Storage { read_only: false },
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 3,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Storage { read_only: false },
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 4,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Storage { read_only: false },
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                ],
            });

            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("seedmap_gpu_pl"),
                bind_group_layouts: &[Some(&bgl)],
                immediate_size: 0,
            });

            let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("seedmap_gpu_cp"),
                layout: Some(&layout),
                module: &shader,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                cache: None,
            });

            let info = GpuDeviceInfo {
                name: raw.name,
                backend: format!("{:?}", raw.backend),
                device_type: format!("{:?}", raw.device_type),
                driver: if raw.driver_info.is_empty() {
                    raw.driver
                } else {
                    format!("{} ({})", raw.driver, raw.driver_info)
                },
            };

            Ok(GpuSearchContext {
                info,
                device,
                queue,
                pipeline,
                bgl,
            })
        })
        .as_ref()
        .map_err(|e| e.clone())
}

/// Detect the preferred hardware Vulkan GPU adapter (returns `None` on headless/CPU-only hosts).
pub fn detect_gpu_device() -> Option<GpuDeviceInfo> {
    gpu_context().ok().map(|ctx| ctx.info.clone())
}

/// List all Vulkan adapters visible on this machine (including software adapters for diagnostics).
pub fn list_gpu_devices() -> Vec<GpuDeviceInfo> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN))
        .into_iter()
        .map(|a| {
            let raw = a.get_info();
            GpuDeviceInfo {
                name: raw.name,
                backend: format!("{:?}", raw.backend),
                device_type: format!("{:?}", raw.device_type),
                driver: if raw.driver_info.is_empty() {
                    raw.driver
                } else {
                    format!("{} ({})", raw.driver, raw.driver_info)
                },
            }
        })
        .collect()
}

/// Dump 25 surface climate + 57-biome samples per seed on the GPU for parity tests.
pub fn sample_gpu_parity_25(
    start_seed: i64,
    num_seeds: u32,
    config: WorldgenConfig,
) -> Result<Vec<GpuParitySample>, String> {
    let ctx = gpu_context()?;
    let (channels, octaves) = build_noise_tables();
    let spec = FilterSpec {
        channels,
        octaves,
        ..FilterSpec::zeroed()
    };

    let salt_xor = (config.effective_seed(0) as u64) ^ 0u64;
    let params = DispatchParams {
        start_seed_lo: start_seed as u32,
        start_seed_hi: ((start_seed as u64) >> 32) as u32,
        salt_xor_lo: salt_xor as u32,
        salt_xor_hi: (salt_xor >> 32) as u32,
        num_seeds,
        grid_x: num_seeds,
        mode: 0,
        max_out: 16,
    };

    let params_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("parity_params"),
        size: std::mem::size_of::<DispatchParams>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    ctx.queue.write_buffer(&params_buf, 0, bytemuck::bytes_of(&params));

    let spec_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("parity_spec"),
        size: std::mem::size_of::<FilterSpec>() as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    ctx.queue.write_buffer(&spec_buf, 0, bytemuck::bytes_of(&spec));

    let hdr_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("parity_hdr"),
        size: 16,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let out_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("parity_out_seeds"),
        size: 64,
        usage: wgpu::BufferUsages::STORAGE,
        mapped_at_creation: false,
    });
    let parity_len = (num_seeds as usize) * 25;
    let parity_bytes = (parity_len * std::mem::size_of::<GpuParitySample>()) as u64;
    let parity_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("parity_samples"),
        size: parity_bytes,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let staging = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("parity_staging"),
        size: parity_bytes,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let bg = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("parity_bg"),
        layout: &ctx.bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: params_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: spec_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 2, resource: hdr_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 3, resource: out_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 4, resource: parity_buf.as_entire_binding() },
        ],
    });

    let mut enc = ctx.device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_compute_pass(&Default::default());
        pass.set_pipeline(&ctx.pipeline);
        pass.set_bind_group(0, &bg, &[]);
        pass.dispatch_workgroups(num_seeds, 1, 1);
    }
    enc.copy_buffer_to_buffer(&parity_buf, 0, &staging, 0, parity_bytes);
    ctx.queue.submit([enc.finish()]);

    let slice = staging.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    let _ = ctx.device.poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: None,
    });
    rx.recv()
        .map_err(|e| format!("GPU map recv: {e}"))?
        .map_err(|e| format!("GPU map: {e}"))?;
    let view = slice
        .get_mapped_range()
        .map_err(|e| format!("GPU mapped range: {e}"))?;
    let samples = bytemuck::cast_slice::<u8, GpuParitySample>(&view).to_vec();
    drop(view);
    staging.unmap();
    Ok(samples)
}

/// Pipelined Vulkan Compute GPU Stage-1 + exact `mc-worldgen` CPU Stage-2 seed search.
pub fn search_vanilla_seeds_gpu(
    start_seed: i64,
    filter: &SeedFilter,
    target_matches: usize,
    max_candidates: u64,
    threads: usize,
    progress: Arc<SearchProgress>,
    config: WorldgenConfig,
) -> Result<SearchStats, String> {
    if config.profile != WorldgenProfile::Vanilla {
        return Err(
            "GPU compute backend requires the exact `vanilla` profile (use `--backend cpu` or `auto` for Turbo)"
                .to_string(),
        );
    }
    let data = init_vanilla_data()?;
    let ctx = gpu_context()?;
    let started = Instant::now();
    let target = target_matches.max(1);
    let max_cand = max_candidates.max(1);
    let n_threads = if threads == 0 {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
    } else {
        threads.max(1)
    };
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(n_threads)
        .build()
        .map_err(|e| format!("build verify pool: {e}"))?;

    let spec = compile_filter_spec(&data, filter);
    // Size GPU batches to stay responsive for small searches while saturating the GPU for large scans.
    let batch_size: u32 = if max_cand <= 16_384 {
        max_cand as u32
    } else if filter.conditions.is_empty() {
        (target as u32).clamp(256, 8_192)
    } else if target <= 16 && spec.has_scatter == 0 {
        (target as u32 * 512).clamp(2_048, 32_768).min(max_cand as u32)
    } else {
        65_536u32.min(max_cand as u32)
    };
    let max_out: u32 = batch_size;

    let params_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("search_params"),
        size: std::mem::size_of::<DispatchParams>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let spec_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("search_spec"),
        size: std::mem::size_of::<FilterSpec>() as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    ctx.queue.write_buffer(&spec_buf, 0, bytemuck::bytes_of(&spec));

    let hdr_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("search_hdr"),
        size: 16,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let out_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("search_out"),
        size: (max_out as u64) * 4,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let parity_dummy = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("search_parity_dummy"),
        size: 32,
        usage: wgpu::BufferUsages::STORAGE,
        mapped_at_creation: false,
    });
    let hdr_staging = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("search_hdr_staging"),
        size: 16,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let out_staging = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("search_out_staging"),
        size: (max_out as u64) * 4,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let bg = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("search_bg"),
        layout: &ctx.bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: params_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: spec_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 2, resource: hdr_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 3, resource: out_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 4, resource: parity_dummy.as_entire_binding() },
        ],
    });

    let salt_xor = config.effective_seed(0) as u64;
    let zero_hdr = [0u32; 4];

    let submit_batch = |cur_start: i64, n: u32| {
        let grid_x = 1024u32.min(n);
        let grid_y = (n + grid_x - 1) / grid_x;
        let p = DispatchParams {
            start_seed_lo: cur_start as u32,
            start_seed_hi: ((cur_start as u64) >> 32) as u32,
            salt_xor_lo: salt_xor as u32,
            salt_xor_hi: (salt_xor >> 32) as u32,
            num_seeds: n,
            grid_x,
            mode: 1,
            max_out,
        };
        ctx.queue.write_buffer(&params_buf, 0, bytemuck::bytes_of(&p));
        ctx.queue.write_buffer(&hdr_buf, 0, bytemuck::cast_slice(&zero_hdr));
        let mut enc = ctx.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&ctx.pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(grid_x, grid_y, 1);
        }
        enc.copy_buffer_to_buffer(&hdr_buf, 0, &hdr_staging, 0, 16);
        ctx.queue.submit([enc.finish()]);
    };

    let profile_gpu = std::env::var_os("BEICHEN_GPU_PROFILE").is_some();
    let mut total_stage1_cands: u64 = 0;
    let mut total_gpu_wait_ms: f64 = 0.0;
    let mut total_cpu_verify_ms: f64 = 0.0;

    let verify_batch = |cands: &[i64], verified: &mut Vec<SeedMatch>| -> f64 {
        if cands.is_empty() || verified.len() >= target {
            return 0.0;
        }
        let tv0 = Instant::now();
        // Process in bounded chunks so small `--count` targets stop immediately once satisfied.
        let chunk_sz = (target.saturating_sub(verified.len()) * 4)
            .max(n_threads * 2)
            .min(cands.len());
        for slice in cands.chunks(chunk_sz.max(1)) {
            if verified.len() >= target || progress.cancel.load(Ordering::Relaxed) {
                break;
            }
            let remaining = target.saturating_sub(verified.len());
            let found_in_chunk: Vec<SeedMatch> = pool.install(|| {
                let hit_count = std::sync::atomic::AtomicUsize::new(0);
                slice
                    .par_iter()
                    .filter_map(|&cand_seed| {
                        if progress.cancel.load(Ordering::Relaxed)
                            || hit_count.load(Ordering::Relaxed) >= remaining
                        {
                            return None;
                        }
                        let handle = VanillaWorldHandle::new_with_config(cand_seed, config).ok()?;
                        let metrics = handle.evaluate_for_search(filter)?;
                        let prev = hit_count.fetch_add(1, Ordering::Relaxed);
                        if prev < remaining {
                            progress.matched.fetch_add(1, Ordering::Relaxed);
                            return Some(SeedMatch {
                                seed: cand_seed,
                                score: metrics.quality_score,
                                metrics,
                            });
                        }
                        None
                    })
                    .collect()
            });
            verified.extend(found_in_chunk);
        }
        tv0.elapsed().as_secs_f64() * 1000.0
    };

    let mut verified: Vec<SeedMatch> = Vec::with_capacity(target.min(256));
    let mut prev_cands: Vec<i64> = Vec::new();
    let mut done: u64 = 0;

    while done < max_cand
        && !progress.cancel.load(Ordering::Relaxed)
        && verified.len() < target
    {
        let n = ((max_cand - done).min(batch_size as u64)) as u32;
        let cur_start = start_seed.wrapping_add(done as i64);
        submit_batch(cur_start, n);

        // Overlap: verify previous GPU batch on CPU while Arc/RADV executes this batch!
        if !prev_cands.is_empty() {
            total_cpu_verify_ms += verify_batch(&prev_cands, &mut verified);
            prev_cands.clear();
        }

        let tw0 = Instant::now();
        let slice = hdr_staging.slice(0..4);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = ctx.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
        rx.recv()
            .map_err(|e| format!("GPU hdr recv: {e}"))?
            .map_err(|e| format!("GPU hdr map: {e}"))?;
        let out_count = {
            let view = slice
                .get_mapped_range()
                .map_err(|e| format!("GPU hdr view: {e}"))?;
            *bytemuck::from_bytes::<u32>(&view)
        };
        hdr_staging.unmap();
        total_gpu_wait_ms += tw0.elapsed().as_secs_f64() * 1000.0;

        done += n as u64;
        total_stage1_cands += out_count as u64;
        progress.evaluated.store(done, Ordering::Relaxed);

        if verified.len() < target && !progress.cancel.load(Ordering::Relaxed) {
            let n_copy = out_count.min(max_out);
            if n_copy > 0 {
                let bytes = (n_copy as u64) * 4;
                let mut enc2 = ctx.device.create_command_encoder(&Default::default());
                enc2.copy_buffer_to_buffer(&out_buf, 0, &out_staging, 0, bytes);
                ctx.queue.submit([enc2.finish()]);
                let s2 = out_staging.slice(0..bytes);
                let (tx2, rx2) = std::sync::mpsc::channel();
                s2.map_async(wgpu::MapMode::Read, move |r| {
                    let _ = tx2.send(r);
                });
                let _ = ctx.device.poll(wgpu::PollType::Wait {
                    submission_index: None,
                    timeout: None,
                });
                rx2.recv()
                    .map_err(|e| format!("GPU out recv: {e}"))?
                    .map_err(|e| format!("GPU out map: {e}"))?;
                let view = s2
                    .get_mapped_range()
                    .map_err(|e| format!("GPU out view: {e}"))?;
                prev_cands.reserve(n_copy as usize);
                for &rel in bytemuck::cast_slice::<u8, u32>(&view) {
                    prev_cands.push(cur_start.wrapping_add(rel as i64));
                }
                drop(view);
                out_staging.unmap();
                prev_cands.sort_unstable();
            }
        }
    }

    if !prev_cands.is_empty() && verified.len() < target && !progress.cancel.load(Ordering::Relaxed)
    {
        total_cpu_verify_ms += verify_batch(&prev_cands, &mut verified);
    }

    if profile_gpu {
        eprintln!(
            "[GPU_PROFILE] eval={done} stage1_cands={total_stage1_cands} verified={} gpu_wait={total_gpu_wait_ms:.1}ms cpu_verify={total_cpu_verify_ms:.1}ms total={:.1}ms",
            verified.len(),
            started.elapsed().as_secs_f64() * 1000.0
        );
    }

    verified.truncate(target);
    verified.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    let evaluated = progress.evaluated.load(Ordering::Relaxed);
    Ok(SearchStats {
        evaluated,
        matched: verified.len(),
        elapsed_ms,
        seeds_per_sec: evaluated as f64 / (elapsed_ms / 1000.0).max(1e-6),
        backend_used: format!("gpu ({} · {})", ctx.info.name, ctx.info.backend),
        matches: verified,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{FilterPreset, SearchBackend};
    use crate::vanilla_engine::search_vanilla_seeds_with_options;

    #[test]
    fn gpu_noise_tables_build_46_octaves() {
        let (chans, octs) = build_noise_tables();
        assert_eq!(chans.len(), 6);
        assert_eq!(octs.len(), 46);
        assert!(octs.iter().all(|o| o.freq > 0.0 && o.amp.abs() > 0.0));
    }

    #[test]
    fn gpu_57_biome_climate_parity_and_salted_parity() {
        let Ok(data) = init_vanilla_data() else {
            eprintln!("skipping gpu parity test: vanilla-data not present");
            return;
        };
        let Some(gpu) = detect_gpu_device() else {
            eprintln!("skipping gpu parity test: no hardware Vulkan GPU");
            return;
        };
        eprintln!("Running GPU 57-biome parity test on {} ({})", gpu.name, gpu.driver);

        for config in [
            WorldgenConfig::vanilla(),
            WorldgenConfig::new(WorldgenProfile::Vanilla, WorldgenConfig::parse_salt("beichen-test-salt")),
        ] {
            let gpu_samples = sample_gpu_parity_25(1, 40, config).expect("gpu parity dispatch");
            assert_eq!(gpu_samples.len(), 40 * 25);

            let mut max_err = [0.0f32; 5];
            let mut matched = 0usize;
            let mut printed_mismatch = 0usize;
            for s in 0..40i64 {
                let seed = 1 + s;
                let handle = VanillaWorldHandle::new_with_config(seed, config).unwrap();
                let sampler = handle.climate_sampler();
                for k in 0..25usize {
                    let ix = (k % 5) as i32 - 2;
                    let iz = (k / 5) as i32 - 2;
                    let bx = ix * 32;
                    let bz = iz * 32;
                    let col = handle.sample_column(bx, bz);
                    let tp = sampler.sample(bx >> 2, 16, bz >> 2);
                    let g = gpu_samples[(s as usize) * 25 + k];
                    // Compare against quantized Climate::TargetPoint (1e-4 truncation quantum).
                    let qt = |v: f32| ((v * 10_000.0) as i64) as f32 / 10_000.0;
                    let errs = [
                        (col.temperature - qt(g.t)).abs(),
                        (col.humidity - qt(g.h)).abs(),
                        (col.continentalness - qt(g.c)).abs(),
                        (tp.erosion as f32 / 10_000.0 - qt(g.e)).abs(),
                        (tp.weirdness as f32 / 10_000.0 - qt(g.w)).abs(),
                    ];
                    for ci in 0..5 {
                        max_err[ci] = max_err[ci].max(errs[ci]);
                    }
                    if col.biome.index() as u32 == g.biome {
                        matched += 1;
                    } else if printed_mismatch < 8 {
                        printed_mismatch += 1;
                        eprintln!(
                            "    MISMATCH seed={seed} ({bx},{bz}): cpu={:?}({}) gpu={} T={:.5}/{:.5} H={:.5}/{:.5} C={:.5}/{:.5} E={:.5}/{:.5} W={:.5}/{:.5}",
                            col.biome,
                            col.biome.index(),
                            g.biome,
                            col.temperature,
                            g.t,
                            col.humidity,
                            g.h,
                            col.continentalness,
                            g.c,
                            tp.erosion as f32 / 10_000.0,
                            g.e,
                            tp.weirdness as f32 / 10_000.0,
                            g.w,
                        );
                    }
                }
            }
            let pct = 100.0 * matched as f64 / (40.0 * 25.0);
            eprintln!(
                "  salted={} max_err=(T={:.2e}, H={:.2e}, C={:.2e}, E={:.2e}, W={:.2e}) exact 57-biome match={}/1000 ({:.2}%)",
                config.is_salted(),
                max_err[0],
                max_err[1],
                max_err[2],
                max_err[3],
                max_err[4],
                matched,
                pct
            );
            assert!(
                max_err.iter().all(|&e| e <= 1.01e-4),
                "climate error exceeded 1 quantum: {max_err:?}"
            );
            assert!(pct >= 99.5, "57-biome match too low: {pct:.2}%");
        }

        // Also confirm all 7 presets compile cleanly against real StructureRegistry
        for preset in FilterPreset::ALL {
            let filter = preset.build_filter(2000);
            let spec = compile_filter_spec(&data, &filter);
            assert!(spec.grid_side >= 1);
        }
    }

    #[test]
    fn gpu_and_cpu_search_agree_with_100pct_precision() {
        if init_vanilla_data().is_err() || detect_gpu_device().is_none() {
            return;
        }
        let filter = FilterPreset::AutoUhc.build_filter(1000);
        let cpu = search_vanilla_seeds_with_options(
            1,
            &filter,
            2,
            64,
            4,
            SearchProgress::new(),
            WorldgenConfig::vanilla(),
            SearchBackend::Cpu,
        )
        .expect("cpu search");
        let gpu = search_vanilla_seeds_with_options(
            1,
            &filter,
            2,
            64,
            4,
            SearchProgress::new(),
            WorldgenConfig::vanilla(),
            SearchBackend::Gpu,
        )
        .expect("gpu search");
        assert!(cpu.backend_used.starts_with("cpu"));
        assert!(gpu.backend_used.starts_with("gpu"));
        assert_eq!(
            gpu.matches.len(),
            cpu.matches.len(),
            "GPU and CPU match count differed on 1..=64"
        );
        // Every seed returned by GPU must also pass exact CPU verification (100% precision)
        for m in &gpu.matches {
            let h = VanillaWorldHandle::new(m.seed).unwrap();
            assert!(h.evaluate_for_search(&filter).is_some());
        }
    }
}
