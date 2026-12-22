//! `beichen-seedmap` — fast CLI & AI-agent interface for the BeichenMC
//! exact Minecraft 26.4 Seed System.
//!
//! Every subcommand supports `--json` for structured agent/automation pipelines.

use std::path::PathBuf;
use std::time::Instant;

use beichen_seedmap::atlas;
use beichen_seedmap::bank::{
    AncientPolicy, CenterVariant, SUPPORTED_BORDER_SIZES, run_bank_scan,
};
#[cfg(feature = "bank")]
use beichen_seedmap::bank::SeedBankRecord;
use beichen_seedmap::biome::{ALL_BIOMES, BiomeCategory, BiomeId};
use beichen_seedmap::render::{MapLayer, MapRenderConfig, write_png};
use beichen_seedmap::scene::VoxelScene;
use beichen_seedmap::search::{
    FilterCondition, FilterPreset, SearchBackend, SearchProgress, SeedFilter,
    default_step_for_radius,
};
use beichen_seedmap::structures::{ALL_STRUCTURES, StructureKind, StructureMask};
use beichen_seedmap::vanilla_engine::{
    VanillaWorldHandle, detect_gpu_device, list_gpu_devices, list_nether_complexes_exact,
    render_3d_vanilla_perspective, render_nether_map, search_vanilla_seeds_with_options,
};
use beichen_seedmap::voxel3d::{Render3DConfig, SkyPreset, Voxel3DConfig};
use beichen_seedmap::{WorldgenConfig, WorldgenProfile, parse_seed};

fn usage() -> &'static str {
    concat!(
        "beichenbiomes-cli — Real Minecraft 26.4 Seed Map, Seed Finder & 3D Renderer\n",
        "(Powered by mc-worldgen: Exact Vanilla 26.4 default + optional Experimental Turbo & decoupled salt)\n",
        "\n",
        "GLOBAL FLAGS (accepted anywhere):\n",
        "  --profile <vanilla|turbo>         Worldgen profile: `vanilla` (default, 100% exact Vanilla 26.4)\n",
        "                                    or `turbo` (experimental fast approximation); alias `--engine`\n",
        "  --salt <hex|u64|text>             Optional decoupled private seed salt (falls back to\n",
        "                                    BEICHEN_WORLDGEN_SALT when omitted); works on both profiles\n",
        "\n",
        "COMMANDS:\n",
        "  sample   --seed <S> --x <X> --z <Z> [--y <Y>] [--json]\n",
        "  info     --seed <S> [--radius <R=1500>] [--step <N>] [--json]\n",
        "  locate   --seed <S> (--biome <B> [--y <Y>] | --structure <ST>) [--x 0] [--z 0] [--max-radius 4000] [--json]\n",
        "           Biomes default to the surface projection, or Y=0 for cave biomes.\n",
        "  search   [--preset <auto_uhc|uhc_tournament|open_arena|balanced_survival|structure_rich|alpine_peaks|any>]\n",
        "           [--backend <auto|cpu|gpu>] [--gpu | --cpu]\n",
        "           [--radius <R=1500>] [--count <N=5>] [--start-seed <S=1>] [--max-candidates <M=500000>]\n",
        "           [--max-ocean-pct <P>] [--min-open-pct <P>] [--center-biome <B1,B2,...>]\n",
        "           [--forbid-center <B_or_cat,...>] [--require-structure <ST[:radius[:count]]>]\n",
        "           [--require-biome <B:min_pct>] [--filter-json <path_or_json>]\n",
        "           [--threads <T=0>] [--seed-list] [--json]\n",
        "  render   --seed <S> --out <map.png> [--radius <R=1500>] [--size <PX=768>]\n",
        "           [--center-x 0] [--center-z 0] [--mode <shaded|biomes|height|continentalness|temperature|humidity|slime>]\n",
        "           [--structures] [--border <R>] [--grid] [--json]\n",
        "  render3d --seed <S> --out <view3d.png> [--x 0] [--z 0] [--y <auto>] [--distance 110]\n",
        "           [--yaw 42] [--pitch -32] [--chunks 6] [--width 1024] [--height 640]\n",
        "           [--y-cut 320] [--no-water] [--no-ao] [--sky <daylight|golden|twilight>] [--threads <T=0>] [--json]\n",
        "  presets  [--json]\n",
        "  devices  [--json]\n",
        "  bench    [--backend <auto|cpu|gpu>] [--gpu | --cpu] [--threads <T=0>] [--json]\n",
        "  bank-scan --border <1500|2000|3000|4000|5000|6000|7000>\n",
        "           [--ancients <any|no_ancients|minimal_ancients|with_ancients|center_ancient>]\n",
        "           [--center <any|clean|mountain|trial|ancient>] [--count <N=500>]\n",
        "           [--start-seed <S=1>] [--max-candidates <M=50000000>] [--max-seconds <S=300>]\n",
        "           [--backend <auto|gpu|cpu>] [--gpu | --cpu] [--threads <T=0>]\n",
        "           [--out <file.jsonl>] [--push-url <URL>] [--token <TOK>] [--json]\n",
        "  bank     <stats|query|push|claim> [--url <URL>] [--token <TOK>] ...\n",
        "  atlas-manifest                    Emit the 16x16 block texture tile manifest as JSON\n",
        "  web-map  --seed <S> --radius <R> [--size 768] --out-png <ow.png> [--nether-png <ne.png>] [--out-meta <meta.json>]\n",
        "  web-mesh --seed <S> --x <X> --z <Z> [--chunks 4] [--y-cut 320] [--threads 2] --out <mesh.bmesh>\n",
    )
}

fn extract_global_config(raw: &[String]) -> Result<(Vec<String>, WorldgenConfig), String> {
    let mut rest = Vec::with_capacity(raw.len());
    let mut profile = WorldgenProfile::Vanilla;
    let mut explicit_salt: Option<String> = None;
    let mut i = 0;
    while i < raw.len() {
        match raw[i].as_str() {
            "--profile" | "--engine" | "--generator" => {
                i += 1;
                let v = raw
                    .get(i)
                    .ok_or("--profile needs `vanilla` or `turbo`")?;
                profile = WorldgenProfile::parse(v)?;
            }
            "--salt" => {
                i += 1;
                let v = raw
                    .get(i)
                    .ok_or("--salt needs a hex/u64/text value")?;
                explicit_salt = Some(v.clone());
            }
            other => rest.push(other.to_string()),
        }
        i += 1;
    }
    let salt = WorldgenConfig::resolve_salt(explicit_salt.as_deref());
    Ok((rest, WorldgenConfig::new(profile, salt)))
}

fn main() {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let (args, wg_config) = match extract_global_config(&raw_args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    };
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print!("{}", usage());
        return;
    }

    let res = match args[0].as_str() {
        "sample" => cmd_sample(&args[1..], wg_config),
        "info" => cmd_info(&args[1..], wg_config),
        "locate" => cmd_locate(&args[1..], wg_config),
        "search" => cmd_search(&args[1..], wg_config),
        "render" => cmd_render(&args[1..], wg_config),
        "render3d" => cmd_render3d(&args[1..], wg_config),
        "presets" => cmd_presets(&args[1..], wg_config),
        "devices" => cmd_devices(&args[1..]),
        "bench" => cmd_bench(&args[1..], wg_config),
        "bank-scan" => cmd_bank_scan(&args[1..], wg_config),
        "bank" => cmd_bank(&args[1..]),
        "atlas-manifest" => cmd_atlas_manifest(),
        "web-map" => cmd_web_map(&args[1..], wg_config),
        "web-mesh" => cmd_web_mesh(&args[1..], wg_config),
        other => Err(format!("unknown subcommand '{other}'\n\n{}", usage())),
    };

    if let Err(err) = res {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

fn parse_probe_y(value: Option<&String>) -> Result<i32, &'static str> {
    value
        .and_then(|s| s.parse().ok())
        .filter(|y| (-64..320).contains(y))
        .ok_or("--y needs a block height from -64 to 319")
}

fn cmd_sample(args: &[String], wg_config: WorldgenConfig) -> Result<(), String> {
    let mut seed: Option<i64> = None;
    let mut x = 0i32;
    let mut y = None;
    let mut z = 0i32;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--seed" => {
                i += 1;
                seed = Some(parse_seed(args.get(i).ok_or("--seed needs value")?)?);
            }
            "--x" => {
                i += 1;
                x = args
                    .get(i)
                    .ok_or("--x needs value")?
                    .parse()
                    .map_err(|e| format!("--x: {e}"))?;
            }
            "--y" => {
                i += 1;
                y = Some(parse_probe_y(args.get(i))?);
            }
            "--z" => {
                i += 1;
                z = args
                    .get(i)
                    .ok_or("--z needs value")?
                    .parse()
                    .map_err(|e| format!("--z: {e}"))?;
            }
            "--json" => json = true,
            other => return Err(format!("unknown flag '{other}'")),
        }
        i += 1;
    }
    let seed = seed.ok_or("--seed is required")?;
    let handle = VanillaWorldHandle::new_with_config(seed, wg_config)?;
    let mut col = handle.sample_column(x, z);
    if let Some(y) = y {
        col.biome = handle.biome_at(x, y, z);
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "generator": handle.generator_id(),
                "profile": wg_config.profile.as_str(),
                "salted": wg_config.is_salted(),
                "seed": seed,
                "x": x,
                "y": y,
                "z": z,
                "biome": col.biome.short_name(),
                "minecraft_id": col.biome.minecraft_id(),
                "category": col.biome.category().name(),
                "surface_y": col.surface_y,
                "continentalness": col.continentalness,
                "temperature": col.temperature,
                "humidity": col.humidity,
            }))
            .unwrap()
        );
    } else {
        println!(
            "[{}] seed={seed} pos=({x}, {}{z}) biome={} ({}) est_y={} cont={:.3} temp={:.3} humid={:.3}",
            handle.generator_label(),
            y.map(|y| format!("{y}, ")).unwrap_or_default(),
            col.biome.display_name(),
            col.biome.minecraft_id(),
            col.surface_y,
            col.continentalness,
            col.temperature,
            col.humidity,
        );
    }
    Ok(())
}

fn cmd_info(args: &[String], wg_config: WorldgenConfig) -> Result<(), String> {
    let mut seed: Option<i64> = None;
    let mut radius = 1500i32;
    let mut step: Option<i32> = None;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--seed" => {
                i += 1;
                seed = Some(parse_seed(args.get(i).ok_or("--seed needs value")?)?);
            }
            "--radius" => {
                i += 1;
                radius = args
                    .get(i)
                    .ok_or("--radius needs value")?
                    .parse()
                    .map_err(|e| format!("--radius: {e}"))?;
            }
            "--step" => {
                i += 1;
                step = Some(
                    args.get(i)
                        .ok_or("--step needs value")?
                        .parse()
                        .map_err(|e| format!("--step: {e}"))?,
                );
            }
            "--json" => json = true,
            other => return Err(format!("unknown flag '{other}'")),
        }
        i += 1;
    }
    let seed = seed.ok_or("--seed is required")?;
    let step = step.unwrap_or_else(|| default_step_for_radius(radius));
    let handle = VanillaWorldHandle::new_with_config(seed, wg_config)?;
    let m = handle.evaluate_metrics(radius, step);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "generator": handle.generator_id(),
                "profile": wg_config.profile.as_str(),
                "salted": wg_config.is_salted(),
                "metrics": m,
            }))
            .unwrap()
        );
    } else {
        println!(
            "BeichenBiomes ({}) — Seed {} (radius ±{}b)",
            handle.generator_label(),
            m.seed,
            m.radius
        );
        println!(
            "  Origin (0,0) biome : {} ({})",
            m.origin_biome.display_name(),
            m.origin_biome.minecraft_id()
        );
        println!(
            "  Vanilla spawn      : ({}, {}, {})",
            m.spawn_point.0, m.spawn_point.1, m.spawn_point.2
        );
        println!("  Quality score      : {:.1} / 100", m.quality_score);
        println!(
            "  Coverage           : ocean {:.1}% | open {:.1}% | forest {:.1}% | mountain {:.1}% | snowy {:.1}% | river {:.1}%",
            m.ocean_pct, m.open_land_pct, m.forest_pct, m.mountain_pct, m.snowy_pct, m.river_pct
        );
        println!(
            "  Land biomes        : {} distinct (mean Y={:.1}, max Y={:.1})",
            m.distinct_land_biomes, m.mean_land_y, m.max_surface_y
        );
        println!("  Top biomes         :");
        for b in m.top_biomes.iter().take(8) {
            println!("    - {:<24} {:5.1}%", b.biome.display_name(), b.percent);
        }
        println!(
            "  Structures (±{}b)  : {} total",
            m.radius,
            m.structures.len()
        );
        for s in m.structures.iter().take(15) {
            println!(
                "    - {:<18} at ({:6}, {:4}, {:6}) [{}]",
                s.kind.display_name(),
                s.x,
                s.y,
                s.z,
                s.biome.short_name()
            );
        }
    }
    Ok(())
}

fn cmd_locate(args: &[String], wg_config: WorldgenConfig) -> Result<(), String> {
    let mut seed: Option<i64> = None;
    let mut biome: Option<BiomeId> = None;
    let mut structure: Option<StructureKind> = None;
    let mut x = 0i32;
    let mut y = None;
    let mut z = 0i32;
    let mut max_radius = 4000i32;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--seed" => {
                i += 1;
                seed = Some(parse_seed(args.get(i).ok_or("--seed needs value")?)?);
            }
            "--biome" => {
                i += 1;
                let s = args.get(i).ok_or("--biome needs value")?;
                biome = Some(BiomeId::from_name(s).ok_or_else(|| format!("unknown biome '{s}'"))?);
            }
            "--structure" => {
                i += 1;
                let s = args.get(i).ok_or("--structure needs value")?;
                structure = Some(
                    StructureKind::from_name(s)
                        .ok_or_else(|| format!("unknown structure '{s}'"))?,
                );
            }
            "--x" => {
                i += 1;
                x = args
                    .get(i)
                    .ok_or("--x needs value")?
                    .parse()
                    .map_err(|e| format!("--x: {e}"))?;
            }
            "--z" => {
                i += 1;
                z = args
                    .get(i)
                    .ok_or("--z needs value")?
                    .parse()
                    .map_err(|e| format!("--z: {e}"))?;
            }
            "--y" => {
                i += 1;
                y = Some(parse_probe_y(args.get(i))?);
            }
            "--max-radius" => {
                i += 1;
                max_radius = args
                    .get(i)
                    .ok_or("--max-radius needs value")?
                    .parse()
                    .map_err(|e| format!("--max-radius: {e}"))?;
            }
            "--json" => json = true,
            other => return Err(format!("unknown flag '{other}'")),
        }
        i += 1;
    }
    let seed = seed.ok_or("--seed is required")?;
    let handle = VanillaWorldHandle::new_with_config(seed, wg_config)?;
    if let Some(target_b) = biome {
        let y = y.or_else(|| (target_b.category() == BiomeCategory::Cave).then_some(0));
        let probe = |x, z| match y {
            Some(y) => handle.biome_at(x, y, z),
            None => handle.sample_column(x, z).biome,
        };
        // Visit each point on the perimeter once, including all four corners.
        let mut found = (probe(x, z) == target_b).then_some((x, z, target_b));
        let step = 32i32;
        if found.is_none() {
            'rings: for r in (step..=max_radius).step_by(step as usize) {
                for s in (-r..r).step_by(step as usize) {
                    for (dx, dz) in [(s, -r), (-s, r), (-r, -s), (r, s)] {
                        if probe(x + dx, z + dz) == target_b {
                            found = Some((x + dx, z + dz, target_b));
                            break 'rings;
                        }
                    }
                }
            }
        }
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "generator": handle.generator_id(),
                    "profile": wg_config.profile.as_str(),
                    "salted": wg_config.is_salted(),
                    "seed": seed,
                    "query": target_b.minecraft_id(),
                    "found": found.map(|(fx, fz, b)| serde_json::json!({
                        "x": fx,
                        "y": y,
                        "z": fz,
                        "biome": b.short_name(),
                        "distance": (((fx - x) as f64).hypot((fz - z) as f64)).round() as i64,
                    }))
                }))
                .unwrap()
            );
        } else if let Some((fx, fz, b)) = found {
            let d = (((fx - x) as f64).hypot((fz - z) as f64)).round() as i64;
            println!(
                "Found {} at ({fx}, {}{fz}) — {d} blocks away",
                b.display_name(),
                y.map(|y| format!("{y}, ")).unwrap_or_default()
            );
        } else {
            println!(
                "No {} found within {max_radius} blocks",
                target_b.display_name()
            );
        }
        return Ok(());
    }
    if let Some(st) = structure {
        if y.is_some() {
            return Err("--y is only supported with --biome".into());
        }
        let mut all = handle.structures_in_rect(
            x - max_radius,
            z - max_radius,
            x + max_radius,
            z + max_radius,
            StructureMask::bit(st),
        );
        all.sort_by_key(|p| {
            let dx = (p.x - x) as i64;
            let dz = (p.z - z) as i64;
            dx * dx + dz * dz
        });
        let found = all.into_iter().next();
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "generator": handle.generator_id(),
                    "profile": wg_config.profile.as_str(),
                    "salted": wg_config.is_salted(),
                    "seed": seed,
                    "query": st.name(),
                    "found": found.map(|p| serde_json::json!({
                        "placement": p,
                        "distance": (((p.x - x) as f64).hypot((p.z - z) as f64)).round() as i64,
                    }))
                }))
                .unwrap()
            );
        } else if let Some(p) = found {
            let d = (((p.x - x) as f64).hypot((p.z - z) as f64)).round() as i64;
            println!(
                "Found {} at ({}, {}, {}) [{}] — {d} blocks away",
                p.kind.display_name(),
                p.x,
                p.y,
                p.z,
                p.biome.short_name()
            );
        } else {
            println!("No {} found within {max_radius} blocks", st.display_name());
        }
        return Ok(());
    }
    Err("either --biome or --structure is required".into())
}

fn cmd_search(args: &[String], wg_config: WorldgenConfig) -> Result<(), String> {
    let mut preset = FilterPreset::AutoUhc;
    let mut preset_explicit = false;
    let mut backend = SearchBackend::Auto;
    let mut radius = 1500i32;
    let mut count = 5usize;
    let mut start_seed = 1i64;
    let mut max_candidates = 500_000u64;
    let mut threads = 0usize;
    let mut json = false;
    let mut seed_list = false;
    let mut filter_json: Option<String> = None;
    let mut extra_conditions: Vec<FilterCondition> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--backend" => {
                i += 1;
                let s = args.get(i).ok_or("--backend needs `auto`, `cpu`, or `gpu`")?;
                backend = SearchBackend::parse(s)?;
            }
            "--gpu" => backend = SearchBackend::Gpu,
            "--cpu" => backend = SearchBackend::Cpu,
            "--seed-list" | "--plain" => seed_list = true,
            "--preset" => {
                i += 1;
                let s = args.get(i).ok_or("--preset needs value")?;
                preset =
                    FilterPreset::from_name(s).ok_or_else(|| format!("unknown preset '{s}'"))?;
                preset_explicit = true;
            }
            "--radius" => {
                i += 1;
                radius = args
                    .get(i)
                    .ok_or("--radius needs value")?
                    .parse()
                    .map_err(|e| format!("--radius: {e}"))?;
            }
            "--count" => {
                i += 1;
                count = args
                    .get(i)
                    .ok_or("--count needs value")?
                    .parse()
                    .map_err(|e| format!("--count: {e}"))?;
            }
            "--start-seed" => {
                i += 1;
                start_seed = parse_seed(args.get(i).ok_or("--start-seed needs value")?)?;
            }
            "--max-candidates" => {
                i += 1;
                max_candidates = args
                    .get(i)
                    .ok_or("--max-candidates needs value")?
                    .parse()
                    .map_err(|e| format!("--max-candidates: {e}"))?;
            }
            "--threads" => {
                i += 1;
                threads = args
                    .get(i)
                    .ok_or("--threads needs value")?
                    .parse()
                    .map_err(|e| format!("--threads: {e}"))?;
            }
            "--max-ocean-pct" => {
                i += 1;
                let v: f32 = args
                    .get(i)
                    .ok_or("--max-ocean-pct needs value")?
                    .parse()
                    .map_err(|e| format!("--max-ocean-pct: {e}"))?;
                extra_conditions.push(FilterCondition::BiomeCoverage {
                    biomes: vec![],
                    categories: vec![BiomeCategory::Ocean],
                    min_pct: None,
                    max_pct: Some(v),
                });
            }
            "--min-open-pct" => {
                i += 1;
                let v: f32 = args
                    .get(i)
                    .ok_or("--min-open-pct needs value")?
                    .parse()
                    .map_err(|e| format!("--min-open-pct: {e}"))?;
                extra_conditions.push(FilterCondition::BiomeCoverage {
                    biomes: vec![],
                    categories: vec![
                        BiomeCategory::Plains,
                        BiomeCategory::Savanna,
                        BiomeCategory::Desert,
                    ],
                    min_pct: Some(v),
                    max_pct: None,
                });
            }
            "--center-biome" => {
                i += 1;
                let list = args
                    .get(i)
                    .ok_or("--center-biome needs comma-separated list")?;
                let mut biomes = Vec::new();
                for item in list.split(',') {
                    biomes.push(
                        BiomeId::from_name(item)
                            .ok_or_else(|| format!("unknown biome '{item}'"))?,
                    );
                }
                extra_conditions.push(FilterCondition::CenterBiomeAllow { biomes, radius: 64 });
            }
            "--forbid-center" => {
                i += 1;
                let list = args
                    .get(i)
                    .ok_or("--forbid-center needs comma-separated list")?;
                let mut biomes = Vec::new();
                let mut categories = Vec::new();
                for item in list.split(',') {
                    if let Some(b) = BiomeId::from_name(item) {
                        biomes.push(b);
                    } else if let Some(c) = BiomeCategory::from_name(item) {
                        categories.push(c);
                    } else {
                        return Err(format!("unknown biome or category '{item}'"));
                    }
                }
                extra_conditions.push(FilterCondition::CenterBiomeDeny {
                    biomes,
                    categories,
                    radius: 64,
                });
            }
            "--require-structure" => {
                i += 1;
                let spec = args
                    .get(i)
                    .ok_or("--require-structure needs ST[:radius[:count]]")?;
                let parts: Vec<&str> = spec.split(':').collect();
                let st = StructureKind::from_name(parts[0])
                    .ok_or_else(|| format!("unknown structure '{}'", parts[0]))?;
                let max_r = parts
                    .get(1)
                    .map(|s| {
                        s.parse::<i32>()
                            .map_err(|e| format!("structure radius: {e}"))
                    })
                    .transpose()?
                    .unwrap_or((radius * 2 / 3).max(500));
                let min_c = parts
                    .get(2)
                    .map(|s| {
                        s.parse::<usize>()
                            .map_err(|e| format!("structure count: {e}"))
                    })
                    .transpose()?
                    .unwrap_or(1);
                extra_conditions.push(FilterCondition::RequireStructure {
                    structure: st,
                    max_radius: max_r,
                    min_count: min_c,
                });
            }
            "--require-biome" => {
                i += 1;
                let spec = args.get(i).ok_or("--require-biome needs BIOME[:min_pct]")?;
                let parts: Vec<&str> = spec.split(':').collect();
                let b = BiomeId::from_name(parts[0])
                    .ok_or_else(|| format!("unknown biome '{}'", parts[0]))?;
                let min_pct = parts
                    .get(1)
                    .map(|s| s.parse::<f32>().map_err(|e| format!("min_pct: {e}")))
                    .transpose()?
                    .unwrap_or(1.0);
                extra_conditions.push(FilterCondition::BiomeCoverage {
                    biomes: vec![b],
                    categories: vec![],
                    min_pct: Some(min_pct),
                    max_pct: None,
                });
            }
            "--filter-json" => {
                i += 1;
                filter_json = Some(
                    args.get(i)
                        .ok_or("--filter-json needs file path or inline JSON")?
                        .clone(),
                );
            }
            "--json" => json = true,
            other => return Err(format!("unknown flag '{other}'")),
        }
        i += 1;
    }

    let mut filter = if let Some(fj) = filter_json {
        let text = if fj.trim_start().starts_with('{') {
            fj
        } else {
            std::fs::read_to_string(&fj).map_err(|e| format!("read {fj}: {e}"))?
        };
        serde_json::from_str::<SeedFilter>(&text).map_err(|e| format!("parse filter JSON: {e}"))?
    } else if !preset_explicit && !extra_conditions.is_empty() {
        SeedFilter {
            radius,
            sample_step: default_step_for_radius(radius),
            conditions: Vec::new(),
        }
    } else {
        preset.build_filter(radius)
    };
    filter.conditions.extend(extra_conditions);

    let progress = SearchProgress::new();
    let stats = search_vanilla_seeds_with_options(
        start_seed,
        &filter,
        count,
        max_candidates,
        threads,
        progress,
        wg_config,
        backend,
    )?;
    if seed_list {
        for m in &stats.matches {
            println!("{}", m.seed);
        }
        eprintln!(
            "[{} · {}] Searched {} seeds in {:.1} ms ({:.0} seeds/s) -> {} matches",
            wg_config.profile.generator_id(),
            stats.backend_used,
            stats.evaluated,
            stats.elapsed_ms,
            stats.seeds_per_sec,
            stats.matched,
        );
    } else if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "generator": wg_config.profile.generator_id(),
                "profile": wg_config.profile.as_str(),
                "salted": wg_config.is_salted(),
                "backend_requested": backend.as_str(),
                "backend_used": stats.backend_used,
                "filter": filter,
                "stats": stats,
            }))
            .unwrap()
        );
    } else {
        println!(
            "[{}{} · {}] Searched {} seeds in {:.1} ms ({:.0} seeds/s) -> {} matches (radius ±{}b):",
            wg_config.profile.generator_id(),
            if wg_config.is_salted() { ", salted" } else { "" },
            stats.backend_used,
            stats.evaluated,
            stats.elapsed_ms,
            stats.seeds_per_sec,
            stats.matched,
            filter.radius
        );
        for (idx, m) in stats.matches.iter().enumerate() {
            println!(
                "  #{:<2} seed={:<12} score={:5.1} origin={:<18} ocean={:4.1}% open={:4.1}% forest={:4.1}% structs={}",
                idx + 1,
                m.seed,
                m.score,
                m.metrics.origin_biome.short_name(),
                m.metrics.ocean_pct,
                m.metrics.open_land_pct,
                m.metrics.forest_pct,
                m.metrics.structures.len(),
            );
        }
    }
    Ok(())
}

fn cmd_render(args: &[String], wg_config: WorldgenConfig) -> Result<(), String> {
    let mut seed: Option<i64> = None;
    let mut out: Option<PathBuf> = None;
    let mut radius = 1500i32;
    let mut size = 768usize;
    let mut center_x = 0.0f32;
    let mut center_z = 0.0f32;
    let mut layer = MapLayer::ShadedBiomes;
    let mut draw_structures = StructureMask::NONE;
    let mut border_radius: Option<i32> = None;
    let mut show_grid = false;
    let mut json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--seed" => {
                i += 1;
                seed = Some(parse_seed(args.get(i).ok_or("--seed needs value")?)?);
            }
            "--out" => {
                i += 1;
                out = Some(PathBuf::from(args.get(i).ok_or("--out needs path")?));
            }
            "--radius" => {
                i += 1;
                radius = args
                    .get(i)
                    .ok_or("--radius needs value")?
                    .parse()
                    .map_err(|e| format!("--radius: {e}"))?;
            }
            "--size" => {
                i += 1;
                size = args
                    .get(i)
                    .ok_or("--size needs value")?
                    .parse()
                    .map_err(|e| format!("--size: {e}"))?;
            }
            "--center-x" => {
                i += 1;
                center_x = args
                    .get(i)
                    .ok_or("--center-x needs value")?
                    .parse()
                    .map_err(|e| format!("--center-x: {e}"))?;
            }
            "--center-z" => {
                i += 1;
                center_z = args
                    .get(i)
                    .ok_or("--center-z needs value")?
                    .parse()
                    .map_err(|e| format!("--center-z: {e}"))?;
            }
            "--mode" => {
                i += 1;
                let s = args.get(i).ok_or("--mode needs value")?;
                layer = MapLayer::from_name(s).ok_or_else(|| format!("unknown mode '{s}'"))?;
            }
            "--structures" => draw_structures = StructureMask::ALL,
            "--border" => {
                i += 1;
                border_radius = Some(
                    args.get(i)
                        .ok_or("--border needs radius")?
                        .parse()
                        .map_err(|e| format!("--border: {e}"))?,
                );
            }
            "--grid" => show_grid = true,
            "--json" => json = true,
            other => return Err(format!("unknown flag '{other}'")),
        }
        i += 1;
    }

    let seed = seed.ok_or("--seed is required")?;
    let out = out.ok_or("--out is required")?;
    let handle = VanillaWorldHandle::new_with_config(seed, wg_config)?;
    let bpp = (2.0 * radius as f32) / (size.max(64) as f32);
    let cfg = MapRenderConfig {
        width: size.max(64),
        height: size.max(64),
        center_x,
        center_z,
        blocks_per_pixel: bpp,
        layer,
        draw_structures,
        border_radius,
        show_grid,
        show_origin: true,
    };
    let t0 = Instant::now();
    let img = handle.render_map(&cfg);
    write_png(&out, &img).map_err(|e| format!("write {}: {e}", out.display()))?;
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "generator": handle.generator_id(),
                "profile": wg_config.profile.as_str(),
                "salted": wg_config.is_salted(),
                "seed": seed,
                "out": out,
                "width": img.width,
                "height": img.height,
                "radius": radius,
                "layer": layer.name(),
                "elapsed_ms": ms,
            }))
            .unwrap()
        );
    } else {
        println!(
            "[{}] Rendered {}x{} ({}) for seed {seed} (±{radius}b) to {} in {:.1} ms",
            handle.generator_label(),
            img.width,
            img.height,
            layer.name(),
            out.display(),
            ms
        );
    }
    Ok(())
}

fn cmd_render3d(args: &[String], wg_config: WorldgenConfig) -> Result<(), String> {
    let mut seed: Option<i64> = None;
    let mut out: Option<PathBuf> = None;
    let mut cfg = Render3DConfig::default();
    let mut threads = 0usize;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--seed" => {
                i += 1;
                seed = Some(parse_seed(args.get(i).ok_or("--seed needs value")?)?);
            }
            "--out" => {
                i += 1;
                out = Some(PathBuf::from(args.get(i).ok_or("--out needs path")?));
            }
            "--x" => {
                i += 1;
                cfg.focus_x = args
                    .get(i)
                    .ok_or("--x needs value")?
                    .parse()
                    .map_err(|e| format!("--x: {e}"))?;
            }
            "--z" => {
                i += 1;
                cfg.focus_z = args
                    .get(i)
                    .ok_or("--z needs value")?
                    .parse()
                    .map_err(|e| format!("--z: {e}"))?;
            }
            "--y" => {
                i += 1;
                cfg.focus_y = Some(
                    args.get(i)
                        .ok_or("--y needs value")?
                        .parse()
                        .map_err(|e| format!("--y: {e}"))?,
                );
            }
            "--distance" => {
                i += 1;
                cfg.distance = args
                    .get(i)
                    .ok_or("--distance needs value")?
                    .parse()
                    .map_err(|e| format!("--distance: {e}"))?;
            }
            "--yaw" => {
                i += 1;
                cfg.yaw_deg = args
                    .get(i)
                    .ok_or("--yaw needs value")?
                    .parse()
                    .map_err(|e| format!("--yaw: {e}"))?;
            }
            "--pitch" => {
                i += 1;
                cfg.pitch_deg = args
                    .get(i)
                    .ok_or("--pitch needs value")?
                    .parse()
                    .map_err(|e| format!("--pitch: {e}"))?;
            }
            "--chunks" => {
                i += 1;
                cfg.chunk_radius = args
                    .get(i)
                    .ok_or("--chunks needs value")?
                    .parse()
                    .map_err(|e| format!("--chunks: {e}"))?;
            }
            "--width" => {
                i += 1;
                cfg.width = args
                    .get(i)
                    .ok_or("--width needs value")?
                    .parse()
                    .map_err(|e| format!("--width: {e}"))?;
            }
            "--height" => {
                i += 1;
                cfg.height = args
                    .get(i)
                    .ok_or("--height needs value")?
                    .parse()
                    .map_err(|e| format!("--height: {e}"))?;
            }
            "--y-cut" => {
                i += 1;
                cfg.voxel.y_cut = args
                    .get(i)
                    .ok_or("--y-cut needs value")?
                    .parse()
                    .map_err(|e| format!("--y-cut: {e}"))?;
            }
            "--threads" => {
                i += 1;
                threads = args
                    .get(i)
                    .ok_or("--threads needs value")?
                    .parse()
                    .map_err(|e| format!("--threads: {e}"))?;
            }
            "--no-water" => cfg.voxel.show_water = false,
            "--no-ao" => cfg.voxel.ambient_occlusion = false,
            "--sky" => {
                i += 1;
                cfg.sky = match args
                    .get(i)
                    .ok_or("--sky needs value")?
                    .to_ascii_lowercase()
                    .as_str()
                {
                    "day" | "daylight" => SkyPreset::Daylight,
                    "golden" | "sunset" | "golden_hour" => SkyPreset::GoldenHour,
                    "twilight" | "night" | "dusk" => SkyPreset::Twilight,
                    other => return Err(format!("unknown sky preset '{other}'")),
                };
            }
            "--json" => json = true,
            other => return Err(format!("unknown flag '{other}'")),
        }
        i += 1;
    }

    let seed = seed.ok_or("--seed is required")?;
    let out = out.ok_or("--out is required")?;
    let handle = VanillaWorldHandle::new_with_config(seed, wg_config)?;
    let t0 = Instant::now();
    let img = render_3d_vanilla_perspective(&handle, &cfg, threads)?;
    write_png(&out, &img).map_err(|e| format!("write {}: {e}", out.display()))?;
    let ms = t0.elapsed().as_secs_f64() * 1000.0;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "generator": handle.generator_id(),
                "profile": wg_config.profile.as_str(),
                "salted": wg_config.is_salted(),
                "seed": seed,
                "out": out,
                "width": img.width,
                "height": img.height,
                "focus": [cfg.focus_x, cfg.focus_y, cfg.focus_z],
                "distance": cfg.distance,
                "yaw_deg": cfg.yaw_deg,
                "pitch_deg": cfg.pitch_deg,
                "chunk_radius": cfg.chunk_radius,
                "y_cut": cfg.voxel.y_cut,
                "sky": cfg.sky.display_name(),
                "elapsed_ms": ms,
            }))
            .unwrap()
        );
    } else {
        println!(
            "[{}] Rendered REAL 3D {}x{} for seed {seed} at ({:.0}, {:.0}) r={}ch y_cut={} to {} in {:.1} ms",
            handle.generator_label(),
            img.width,
            img.height,
            cfg.focus_x,
            cfg.focus_z,
            cfg.chunk_radius,
            cfg.voxel.y_cut,
            out.display(),
            ms
        );
    }
    Ok(())
}

fn cmd_presets(args: &[String], wg_config: WorldgenConfig) -> Result<(), String> {
    let json = args.iter().any(|a| a == "--json");
    if json {
        let list: Vec<_> = FilterPreset::ALL
            .iter()
            .map(|p| {
                serde_json::json!({
                    "id": p.name(),
                    "display_name": p.display_name(),
                    "filter": p.build_filter(1500),
                })
            })
            .collect();
        let biomes: Vec<_> = ALL_BIOMES.iter().map(|b| b.short_name()).collect();
        let structures: Vec<_> = ALL_STRUCTURES.iter().map(|s| s.name()).collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "generator": wg_config.profile.generator_id(),
                "profile": wg_config.profile.as_str(),
                "salted": wg_config.is_salted(),
                "presets": list,
                "biomes": biomes,
                "structures": structures,
            }))
            .unwrap()
        );
    } else {
        println!("Built-in filter presets ({}):", wg_config.profile.generator_id());
        for p in FilterPreset::ALL {
            println!("  - {:<20} {}", p.name(), p.display_name());
        }
    }
    Ok(())
}

fn cmd_devices(args: &[String]) -> Result<(), String> {
    let json = args.iter().any(|a| a == "--json");
    let preferred = detect_gpu_device();
    let all = list_gpu_devices();
    let cpu_threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "gpu_compiled": cfg!(feature = "gpu"),
                "preferred_gpu": preferred,
                "vulkan_adapters": all,
                "cpu_threads": cpu_threads,
            }))
            .unwrap()
        );
    } else {
        println!("BeichenBiomes Compute Backends:");
        println!("  CPU threads  : {cpu_threads}");
        if !cfg!(feature = "gpu") {
            println!("  Vulkan GPU   : disabled at compile time (rebuild with `--features gpu`)");
        } else if let Some(gpu) = &preferred {
            println!(
                "  Preferred GPU: {} ({} · {} · {})",
                gpu.name, gpu.device_type, gpu.backend, gpu.driver
            );
        } else {
            println!("  Preferred GPU: none (headless / software-only — will use CPU)");
        }
        if !all.is_empty() {
            println!("  All Vulkan adapters ({}):", all.len());
            for a in &all {
                println!(
                    "    - {} [{} · {} · {}]",
                    a.name, a.device_type, a.backend, a.driver
                );
            }
        }
    }
    Ok(())
}

fn cmd_bench(args: &[String], wg_config: WorldgenConfig) -> Result<(), String> {
    let mut threads = 0usize;
    let mut backend = SearchBackend::Auto;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--backend" => {
                i += 1;
                let s = args.get(i).ok_or("--backend needs `auto`, `cpu`, or `gpu`")?;
                backend = SearchBackend::parse(s)?;
            }
            "--gpu" => backend = SearchBackend::Gpu,
            "--cpu" => backend = SearchBackend::Cpu,
            "--threads" => {
                i += 1;
                threads = args
                    .get(i)
                    .ok_or("--threads needs value")?
                    .parse()
                    .map_err(|e| format!("--threads: {e}"))?;
            }
            "--samples" | "--search-seeds" => {
                i += 1; // kept for backward CLI compatibility
            }
            "--json" => json = true,
            other => return Err(format!("unknown flag '{other}'")),
        }
        i += 1;
    }

    let handle = VanillaWorldHandle::new_with_config(20260930, wg_config)?;
    // Warm one-time asset tables & thread-local BiomeSource so steady-state 2D render speed is measured cleanly.
    let _ = handle.sample_column(0, 0);
    let _ = handle.climate_sampler();
    let rcfg_pure = MapRenderConfig {
        width: 512,
        height: 512,
        blocks_per_pixel: 6.0,
        layer: MapLayer::ShadedBiomes,
        draw_structures: StructureMask::NONE,
        border_radius: Some(1500),
        show_grid: true,
        show_origin: true,
        ..Default::default()
    };
    let _ = handle.render_map(&rcfg_pure);
    let t0 = Instant::now();
    let img = handle.render_map(&rcfg_pure);
    let render_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let filter = FilterPreset::TournamentUhc.build_filter(2000);
    let scan_cands = if matches!(backend, SearchBackend::Cpu)
        || (matches!(backend, SearchBackend::Auto) && detect_gpu_device().is_none())
    {
        10_000
    } else {
        1_000_000
    };
    let stats = search_vanilla_seeds_with_options(
        1,
        &filter,
        10_000,
        scan_cands,
        threads,
        SearchProgress::new(),
        wg_config,
        backend,
    )?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "generator": handle.generator_id(),
                "profile": wg_config.profile.as_str(),
                "salted": wg_config.is_salted(),
                "backend_used": stats.backend_used,
                "render_512x512_ms": render_ms,
                "search_evaluated": stats.evaluated,
                "search_matched": stats.matched,
                "search_seeds_per_sec": stats.seeds_per_sec,
                "sink": img.rgba[0],
            }))
            .unwrap()
        );
    } else {
        println!(
            "BeichenBiomes Real-Vanilla Benchmark ({} · {}):",
            handle.generator_label(),
            stats.backend_used
        );
        println!("  512x512 Shaded 5D map       : {:.1} ms", render_ms);
        println!(
            "  Tournament UHC Seed search  : {:.1} seeds/s ({} eval -> {} matches in {:.1} ms)",
            stats.seeds_per_sec, stats.evaluated, stats.matched, stats.elapsed_ms
        );
    }
    Ok(())
}

fn cmd_bank_scan(args: &[String], wg_config: WorldgenConfig) -> Result<(), String> {
    let mut border_size = 3000i32;
    let mut ancient_policy = AncientPolicy::Any;
    let mut center_variant = CenterVariant::Any;
    let mut count = 500usize;
    let mut start_seed = 1i64;
    let mut max_candidates = 50_000_000u64;
    let mut max_seconds = 300u64;
    let mut threads = 0usize;
    let mut backend = SearchBackend::Auto;
    let mut out_path: Option<PathBuf> = None;
    let mut push_url: Option<String> = None;
    let mut token: Option<String> = None;
    let mut json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--border" | "--size" => {
                i += 1;
                border_size = args
                    .get(i)
                    .ok_or("--border needs value (e.g. 1500..7000)")?
                    .parse()
                    .map_err(|e| format!("--border: {e}"))?;
            }
            "--ancients" => {
                i += 1;
                let s = args.get(i).ok_or("--ancients needs value")?;
                ancient_policy = AncientPolicy::parse(s)?;
            }
            "--center" => {
                i += 1;
                let s = args.get(i).ok_or("--center needs value")?;
                center_variant = CenterVariant::parse(s)?;
            }
            "--count" => {
                i += 1;
                count = args
                    .get(i)
                    .ok_or("--count needs value")?
                    .parse()
                    .map_err(|e| format!("--count: {e}"))?;
            }
            "--start-seed" => {
                i += 1;
                let s = args.get(i).ok_or("--start-seed needs value")?;
                start_seed = parse_seed(s).map_err(|e| e.to_string())?;
            }
            "--max-candidates" => {
                i += 1;
                max_candidates = args
                    .get(i)
                    .ok_or("--max-candidates needs value")?
                    .parse()
                    .map_err(|e| format!("--max-candidates: {e}"))?;
            }
            "--max-seconds" => {
                i += 1;
                max_seconds = args
                    .get(i)
                    .ok_or("--max-seconds needs value")?
                    .parse()
                    .map_err(|e| format!("--max-seconds: {e}"))?;
            }
            "--threads" => {
                i += 1;
                threads = args
                    .get(i)
                    .ok_or("--threads needs value")?
                    .parse()
                    .map_err(|e| format!("--threads: {e}"))?;
            }
            "--backend" => {
                i += 1;
                let s = args.get(i).ok_or("--backend needs auto|cpu|gpu")?;
                backend = SearchBackend::parse(s)?;
            }
            "--gpu" => backend = SearchBackend::Gpu,
            "--cpu" => backend = SearchBackend::Cpu,
            "--out" => {
                i += 1;
                out_path = Some(PathBuf::from(args.get(i).ok_or("--out needs path")?));
            }
            "--push-url" | "--url" => {
                i += 1;
                push_url = Some(args.get(i).ok_or("--push-url needs URL")?.clone());
            }
            "--token" => {
                i += 1;
                token = Some(args.get(i).ok_or("--token needs value")?.clone());
            }
            "--json" => json = true,
            other => return Err(format!("unknown flag '{other}'")),
        }
        i += 1;
    }

    if !SUPPORTED_BORDER_SIZES.contains(&border_size) && (border_size < 1000 || border_size > 10000)
    {
        return Err(format!(
            "border size {border_size} out of range (expected 1500..7000)"
        ));
    }

    let res = run_bank_scan(
        border_size,
        ancient_policy,
        center_variant,
        start_seed,
        count.max(1),
        max_candidates.max(1),
        max_seconds,
        threads,
        wg_config,
        backend,
        SearchProgress::new(),
    )?;

    if let Some(ref path) = out_path {
        use std::io::Write;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("create dir {}: {e}", parent.display()))?;
            }
        }
        let mut f = std::fs::File::create(path)
            .map_err(|e| format!("create {}: {e}", path.display()))?;
        for rec in &res.records {
            let line = serde_json::to_string(rec).map_err(|e| format!("serialize: {e}"))?;
            writeln!(f, "{line}").map_err(|e| format!("write {}: {e}", path.display()))?;
        }
        eprintln!(
            "Wrote {} tagged records to {}",
            res.records.len(),
            path.display()
        );
    }

    if let Some(ref url) = push_url {
        #[cfg(feature = "bank")]
        {
            let tok = token
                .clone()
                .or_else(|| std::env::var("BEICHEN_SEED_BANK_TOKEN").ok())
                .unwrap_or_default();
            let client = beichen_seedmap::bank::client::BankClient::new(url, tok);
            let mut ins = 0u64;
            let mut upd = 0u64;
            for chunk in res.records.chunks(250) {
                let pr = client.push_batch(chunk)?;
                ins += pr.inserted;
                upd += pr.updated;
            }
            eprintln!("Uploaded to {url}: inserted={ins}, updated={upd}");
        }
        #[cfg(not(feature = "bank"))]
        {
            let _ = (url, &token);
            return Err("rebuild with `--features bank` to push over HTTP".to_string());
        }
    }

    if json {
        println!("{}", serde_json::to_string_pretty(&res).unwrap());
    } else {
        println!(
            "[bank-scan {}x{} · {} · {} · {}] Evaluated {} seeds in {:.1} ms ({:.0} seeds/s) -> {} vetted seeds:",
            res.border_size,
            res.border_size,
            res.ancient_policy,
            res.center_variant,
            res.backend_used,
            res.evaluated,
            res.elapsed_ms,
            res.seeds_per_sec,
            res.matched
        );
        for (idx, r) in res.records.iter().take(15).enumerate() {
            println!(
                "  #{:<3} seed={:<14} score={:5.1} vil={} ({}/{}/{}/{}) anc={} 00w={:4.1}% lush={:4.1}% [{}]",
                idx + 1,
                r.seed,
                r.quality_score,
                r.villages_total,
                r.villages_nw,
                r.villages_ne,
                r.villages_sw,
                r.villages_se,
                r.ancient_cities,
                r.water_00_pct,
                r.border_lush_pct,
                r.tags.join(",")
            );
        }
    }
    Ok(())
}

#[cfg(feature = "bank")]
fn cmd_bank(args: &[String]) -> Result<(), String> {
    use beichen_seedmap::bank::client::{BankClient, BankConfig, BankQuery};
    if args.is_empty() {
        return Err("bank requires a subcommand: stats | query | push | claim".to_string());
    }
    let sub = args[0].as_str();
    let cfg = BankConfig::load();
    let mut url = cfg.bank_url.clone();
    let mut token = cfg.token.clone();
    let mut border_size: Option<i32> = None;
    let mut ancients = AncientPolicy::Any;
    let mut center = CenterVariant::Any;
    let mut min_score: Option<f32> = None;
    let mut unused_only = false;
    let mut limit = 25usize;
    let mut file_path: Option<PathBuf> = None;
    let mut seed_arg: Option<String> = None;
    let mut note = String::new();
    let mut json = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--url" => {
                i += 1;
                url = args.get(i).ok_or("--url needs value")?.clone();
            }
            "--token" => {
                i += 1;
                token = args.get(i).ok_or("--token needs value")?.clone();
            }
            "--border" => {
                i += 1;
                border_size = Some(
                    args.get(i)
                        .ok_or("--border needs value")?
                        .parse()
                        .map_err(|e| format!("--border: {e}"))?,
                );
            }
            "--ancients" => {
                i += 1;
                ancients = AncientPolicy::parse(args.get(i).ok_or("--ancients needs value")?)?;
            }
            "--center" => {
                i += 1;
                center = CenterVariant::parse(args.get(i).ok_or("--center needs value")?)?;
            }
            "--min-score" => {
                i += 1;
                min_score = Some(
                    args.get(i)
                        .ok_or("--min-score needs value")?
                        .parse()
                        .map_err(|e| format!("--min-score: {e}"))?,
                );
            }
            "--unused" => unused_only = true,
            "--limit" => {
                i += 1;
                limit = args
                    .get(i)
                    .ok_or("--limit needs value")?
                    .parse()
                    .map_err(|e| format!("--limit: {e}"))?;
            }
            "--file" => {
                i += 1;
                file_path = Some(PathBuf::from(args.get(i).ok_or("--file needs path")?));
            }
            "--seed" => {
                i += 1;
                seed_arg = Some(args.get(i).ok_or("--seed needs value")?.clone());
            }
            "--note" => {
                i += 1;
                note = args.get(i).ok_or("--note needs value")?.clone();
            }
            "--json" => json = true,
            other => return Err(format!("unknown flag '{other}'")),
        }
        i += 1;
    }

    if url.trim().is_empty() {
        return Err(
            "Seed Bank URL not configured (pass `--url <URL>` or set BEICHEN_SEED_BANK_URL)"
                .to_string(),
        );
    }
    let client = BankClient::new(url, token);
    match sub {
        "stats" => {
            let st = client.stats()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&st).unwrap());
            } else {
                println!(
                    "Seed Bank: {} total seeds ({} unused)",
                    st.total_seeds, st.total_unused
                );
                for b in &st.buckets {
                    println!(
                        "  {:4}x{:<4} total={:<5} unused={:<5} no_anc={:<4} min_anc={:<4} with_anc={:<4} 00_anc={:<3} 00_tri={:<3} 00_mtn={:<3} top={:.1}",
                        b.border_size,
                        b.border_size,
                        b.total,
                        b.unused,
                        b.no_ancients,
                        b.minimal_ancients,
                        b.with_ancients,
                        b.center_ancient,
                        b.center_trial,
                        b.center_mountain,
                        b.top_score
                    );
                }
            }
            Ok(())
        }
        "query" => {
            let resp = client.query_seeds(&BankQuery {
                border_size,
                ancient_policy: ancients,
                center_variant: center,
                min_score,
                min_villages: None,
                unused_only,
                tag: None,
                sort: "score".to_string(),
                limit,
                offset: 0,
            })?;
            if json {
                println!("{}", serde_json::to_string_pretty(&resp).unwrap());
            } else {
                println!("Matched {} seeds (showing {}):", resp.total, resp.seeds.len());
                for (idx, r) in resp.seeds.iter().enumerate() {
                    println!(
                        "  #{:<3} {:4}x{:<4} seed={:<14} score={:5.1} vil={}({}/{}/{}/{}) anc={} used={} [{}]",
                        idx + 1,
                        r.border_size,
                        r.border_size,
                        r.seed,
                        r.quality_score,
                        r.villages_total,
                        r.villages_nw,
                        r.villages_ne,
                        r.villages_sw,
                        r.villages_se,
                        r.ancient_cities,
                        r.used_count,
                        r.tags.join(",")
                    );
                }
            }
            Ok(())
        }
        "push" => {
            let p = file_path.ok_or("bank push requires `--file <records.jsonl>`")?;
            let raw = std::fs::read_to_string(&p)
                .map_err(|e| format!("read {}: {e}", p.display()))?;
            let mut recs = Vec::new();
            for line in raw.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let rec: SeedBankRecord = serde_json::from_str(trimmed)
                    .map_err(|e| format!("parse jsonl line: {e}"))?;
                recs.push(rec);
            }
            let mut ins = 0u64;
            let mut upd = 0u64;
            for chunk in recs.chunks(250) {
                let pr = client.push_batch(chunk)?;
                ins += pr.inserted;
                upd += pr.updated;
            }
            println!(
                "Pushed {} records from {}: inserted={ins}, updated={upd}",
                recs.len(),
                p.display()
            );
            Ok(())
        }
        "claim" => {
            let s = seed_arg.ok_or("bank claim requires `--seed <S>`")?;
            let bs = border_size.ok_or("bank claim requires `--border <W>`")?;
            client.claim_seed(&s, bs, &note)?;
            println!("Claimed seed {s} ({bs}x{bs})");
            Ok(())
        }
        other => Err(format!(
            "unknown bank subcommand '{other}' (expected stats|query|push|claim)"
        )),
    }
}

#[cfg(not(feature = "bank"))]
fn cmd_bank(_args: &[String]) -> Result<(), String> {
    Err("bank subcommand requires building with `--features bank`".to_string())
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((input.len() + 2) / 3 * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn build_atlas_tile_names() -> Vec<String> {
    let mut tiles = vec![String::new(); atlas::ATLAS_TILES];
    for &(idx, path) in atlas::JAR_TILE_PATHS {
        let short = path
            .strip_prefix("assets/minecraft/textures/block/")
            .unwrap_or(path)
            .strip_suffix(".png")
            .unwrap_or(path);
        tiles[idx as usize] = short.to_string();
    }
    tiles
}

fn cmd_atlas_manifest() -> Result<(), String> {
    let tiles = build_atlas_tile_names();
    println!(
        "{}",
        serde_json::to_string(&serde_json::json!({
            "cols": atlas::ATLAS_COLS,
            "rows": atlas::ATLAS_ROWS,
            "tile_px": atlas::TILE_PX,
            "tiles": tiles,
        }))
        .unwrap()
    );
    Ok(())
}

fn snap_playable_checkpoint(handle: &VanillaWorldHandle, tx: i32, tz: i32, border_r: i32) -> (i32, i32, i32, BiomeId) {
    let is_ok = |b: BiomeId| {
        !matches!(
            b.category(),
            BiomeCategory::Ocean | BiomeCategory::River | BiomeCategory::Swamp
        )
    };
    let c0 = handle.sample_column(tx, tz);
    if is_ok(c0.biome) {
        return (tx, c0.surface_y, tz, c0.biome);
    }
    let lim = (border_r - 48).max(64);
    for step in [48i32, 96, 144, 192] {
        for &(dx, dz) in &[
            (0, -step),
            (0, step),
            (-step, 0),
            (step, 0),
            (-step, -step),
            (step, -step),
            (-step, step),
            (step, step),
        ] {
            let nx = (tx + dx).clamp(-lim, lim);
            let nz = (tz + dz).clamp(-lim, lim);
            let c = handle.sample_column(nx, nz);
            if is_ok(c.biome) {
                return (nx, c.surface_y, nz, c.biome);
            }
        }
    }
    (tx, c0.surface_y, tz, c0.biome)
}

fn cmd_web_map(args: &[String], wg_config: WorldgenConfig) -> Result<(), String> {
    let mut seed: Option<i64> = None;
    let mut radius = 1500i32;
    let mut size = 768usize;
    let mut out_png: Option<PathBuf> = None;
    let mut nether_png: Option<PathBuf> = None;
    let mut out_meta: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--seed" => {
                i += 1;
                seed = Some(parse_seed(args.get(i).ok_or("--seed needs value")?)?);
            }
            "--radius" => {
                i += 1;
                radius = args
                    .get(i)
                    .ok_or("--radius needs value")?
                    .parse()
                    .map_err(|e| format!("--radius: {e}"))?;
            }
            "--size" => {
                i += 1;
                size = args
                    .get(i)
                    .ok_or("--size needs value")?
                    .parse()
                    .map_err(|e| format!("--size: {e}"))?;
            }
            "--out-png" => {
                i += 1;
                out_png = Some(PathBuf::from(args.get(i).ok_or("--out-png needs path")?));
            }
            "--nether-png" => {
                i += 1;
                nether_png = Some(PathBuf::from(args.get(i).ok_or("--nether-png needs path")?));
            }
            "--out-meta" => {
                i += 1;
                out_meta = Some(PathBuf::from(args.get(i).ok_or("--out-meta needs path")?));
            }
            other => return Err(format!("unknown flag '{other}'")),
        }
        i += 1;
    }

    let seed = seed.ok_or("--seed is required")?;
    let out_png = out_png.ok_or("--out-png is required")?;
    let t0 = Instant::now();
    let handle = VanillaWorldHandle::new_with_config(seed, wg_config)?;

    let border_r = radius.max(250);
    let view_r = ((border_r as f32) * 1.10).round() as i32;
    let px_size = size.clamp(256, 1536);
    let bpp = (2.0 * view_r as f32) / (px_size as f32);

    let img = handle.render_map(&MapRenderConfig {
        width: px_size,
        height: px_size,
        center_x: 0.0,
        center_z: 0.0,
        blocks_per_pixel: bpp,
        layer: MapLayer::ShadedBiomes,
        draw_structures: StructureMask::NONE,
        border_radius: None,
        show_grid: false,
        show_origin: false,
    });
    if let Some(parent) = out_png.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    write_png(&out_png, &img).map_err(|e| format!("write {}: {e}", out_png.display()))?;

    // Fast 192x192 biome-ID lookup grid for zero-latency exact biome hover in the browser.
    let grid_n = 192usize;
    let grid_bpp = (2.0 * view_r as f32) / (grid_n as f32);
    let mut ow_grid = vec![0u8; grid_n * grid_n];
    for gy in 0..grid_n {
        let wz = ((gy as f32 + 0.5) - grid_n as f32 * 0.5) * grid_bpp;
        for gx in 0..grid_n {
            let wx = ((gx as f32 + 0.5) - grid_n as f32 * 0.5) * grid_bpp;
            ow_grid[gy * grid_n + gx] = handle.sample_column(wx.floor() as i32, wz.floor() as i32).biome as u8;
        }
    }

    // Exact Overworld structures across the visible map.
    let ow_structs: Vec<serde_json::Value> = handle
        .structures_in_rect(-view_r, -view_r, view_r, view_r, StructureMask::ALL)
        .into_iter()
        .map(|s| {
            serde_json::json!({
                "kind": s.kind.name(),
                "label": s.kind.display_name(),
                "x": s.x,
                "z": s.z,
                "biome": s.biome.display_name(),
                "in_border": s.x.abs() <= border_r && s.z.abs() <= border_r,
            })
        })
        .collect();

    // Exact Nether biome map & structures inside the scaled Nether border.
    let nether_r = (border_r / 8).clamp(320, 1024);
    let nether_view_r = ((nether_r as f32) * 1.15).round() as i32;
    let nether_grid_b64 = if let Some(ref np) = nether_png {
        let (nimg, ngrid) = render_nether_map(handle.effective_seed, nether_view_r, 512);
        if let Some(parent) = np.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        write_png(np, &nimg).map_err(|e| format!("write {}: {e}", np.display()))?;
        Some(encode_base64(&ngrid))
    } else {
        None
    };

    let nether_structs: Vec<serde_json::Value> =
        list_nether_complexes_exact(handle.effective_seed, nether_view_r)
            .into_iter()
            .map(|(is_fort, nx, nz)| {
                serde_json::json!({
                    "kind": if is_fort { "nether_fortress" } else { "bastion_remnant" },
                    "label": if is_fort { "Nether Fortress" } else { "Bastion Remnant" },
                    "x": nx,
                    "z": nz,
                    "ow_x": nx * 8,
                    "ow_z": nz * 8,
                    "in_border": nx.abs() <= nether_r && nz.abs() <= nether_r,
                })
            })
            .collect();

    // 9 smart 3D checkpoints: 0,0 + 8 worldborder-adjacent spawn points (N/NE/E/SE/S/SW/W/NW).
    let edge = ((border_r as f32) * 0.90).round() as i32;
    let diag = ((border_r as f32) * 0.87).round() as i32;
    let raw_cps: [(&str, &str, i32, i32); 9] = [
        ("00", "0,0 Arena", 0, 0),
        ("nw", "Borde NW", -diag, -diag),
        ("n", "Borde N", 0, -edge),
        ("ne", "Borde NE", diag, -diag),
        ("e", "Borde E", edge, 0),
        ("se", "Borde SE", diag, diag),
        ("s", "Borde S", 0, edge),
        ("sw", "Borde SW", -diag, diag),
        ("w", "Borde W", -edge, 0),
    ];
    let checkpoints: Vec<serde_json::Value> = raw_cps
        .iter()
        .map(|&(id, label, tx, tz)| {
            let (x, y, z, biome) = if id == "00" {
                let c = handle.sample_column(0, 0);
                (0, c.surface_y, 0, c.biome)
            } else {
                snap_playable_checkpoint(&handle, tx, tz, border_r)
            };
            serde_json::json!({
                "id": id,
                "label": label,
                "x": x,
                "y": y,
                "z": z,
                "biome": biome.display_name(),
                "biome_id": biome.short_name(),
                "category": biome.category().name(),
            })
        })
        .collect();

    let mut biome_names = vec![String::new(); 256];
    for &b in &ALL_BIOMES {
        biome_names[b as usize] = b.display_name().to_string();
    }

    let meta = serde_json::json!({
        "seed": seed.to_string(),
        "border_radius": border_r,
        "border_size": border_r * 2,
        "view_radius": view_r,
        "image_size": px_size,
        "nether_radius": nether_r,
        "nether_view_radius": nether_view_r,
        "biome_grid_size": grid_n,
        "biome_grid_b64": encode_base64(&ow_grid),
        "biome_names": biome_names,
        "nether_grid_size": 128,
        "nether_grid_b64": nether_grid_b64,
        "nether_biome_names": [
            "Nether Wastes",
            "Crimson Forest",
            "Warped Forest",
            "Soul Sand Valley",
            "Basalt Deltas"
        ],
        "structures": ow_structs,
        "nether_structures": nether_structs,
        "checkpoints": checkpoints,
        "elapsed_ms": t0.elapsed().as_secs_f64() * 1000.0,
    });

    let encoded = serde_json::to_string(&meta).unwrap();
    if let Some(mp) = out_meta {
        if let Some(parent) = mp.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&mp, &encoded).map_err(|e| format!("write {}: {e}", mp.display()))?;
    } else {
        println!("{encoded}");
    }
    Ok(())
}

fn cmd_web_mesh(args: &[String], wg_config: WorldgenConfig) -> Result<(), String> {
    use std::io::Write;

    let mut seed: Option<i64> = None;
    let mut x = 0i32;
    let mut z = 0i32;
    let mut chunks = 4i32;
    let mut y_cut = 320i32;
    let mut threads = 2usize;
    let mut out: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--seed" => {
                i += 1;
                seed = Some(parse_seed(args.get(i).ok_or("--seed needs value")?)?);
            }
            "--x" => {
                i += 1;
                x = args
                    .get(i)
                    .ok_or("--x needs value")?
                    .parse()
                    .map_err(|e| format!("--x: {e}"))?;
            }
            "--z" => {
                i += 1;
                z = args
                    .get(i)
                    .ok_or("--z needs value")?
                    .parse()
                    .map_err(|e| format!("--z: {e}"))?;
            }
            "--chunks" => {
                i += 1;
                chunks = args
                    .get(i)
                    .ok_or("--chunks needs value")?
                    .parse::<i32>()
                    .map_err(|e| format!("--chunks: {e}"))?
                    .clamp(2, 7);
            }
            "--y-cut" => {
                i += 1;
                y_cut = args
                    .get(i)
                    .ok_or("--y-cut needs value")?
                    .parse::<i32>()
                    .map_err(|e| format!("--y-cut: {e}"))?
                    .clamp(-60, 320);
            }
            "--threads" => {
                i += 1;
                threads = args
                    .get(i)
                    .ok_or("--threads needs value")?
                    .parse::<usize>()
                    .map_err(|e| format!("--threads: {e}"))?
                    .clamp(1, 16);
            }
            "--out" => {
                i += 1;
                out = Some(PathBuf::from(args.get(i).ok_or("--out needs path")?));
            }
            other => return Err(format!("unknown flag '{other}'")),
        }
        i += 1;
    }

    let seed = seed.ok_or("--seed is required")?;
    let out = out.ok_or("--out is required")?;
    let t0 = Instant::now();
    let handle = VanillaWorldHandle::new_with_config(seed, wg_config)?;
    let mut scene = VoxelScene::new(&handle, threads)?;
    let cx = x.div_euclid(16);
    let cz = z.div_euclid(16);
    let disk = VoxelScene::disk(cx, cz, chunks);

    let cfg = Voxel3DConfig {
        y_cut,
        show_water: true,
        ambient_occlusion: true,
    };

    let mut opaque_bytes: Vec<u8> = Vec::with_capacity(disk.len() * 64_000);
    let mut water_bytes: Vec<u8> = Vec::with_capacity(disk.len() * 8_000);
    let mut opaque_verts: u32 = 0;
    let mut water_verts: u32 = 0;
    let mut min_y = i32::MAX;
    let mut max_y = i32::MIN;
    let mut center_top_y = f32::NEG_INFINITY;
    let fx = x as f32;
    let fz = z as f32;

    let push_verts = |dst: &mut Vec<u8>,
                      verts: &[beichen_seedmap::voxel3d::VoxelVertex],
                      min_y: &mut i32,
                      max_y: &mut i32,
                      center_top_y: &mut f32| {
        for v in verts {
            dst.extend_from_slice(&v.pos[0].to_le_bytes());
            dst.extend_from_slice(&v.pos[1].to_le_bytes());
            dst.extend_from_slice(&v.pos[2].to_le_bytes());
            dst.extend_from_slice(&v.color);
            dst.extend_from_slice(&v.meta);
            let iy = v.pos[1].floor() as i32;
            if iy < *min_y {
                *min_y = iy;
            }
            if iy > *max_y {
                *max_y = iy;
            }
            if (v.pos[0] - fx).abs() <= 10.0 && (v.pos[2] - fz).abs() <= 10.0 && v.pos[1] > *center_top_y {
                *center_top_y = v.pos[1];
            }
        }
    };

    let stats = scene.render(&disk, cfg, || false, |mesh| {
        opaque_verts += mesh.opaque.len() as u32;
        water_verts += mesh.water.len() as u32;
        push_verts(&mut opaque_bytes, &mesh.opaque, &mut min_y, &mut max_y, &mut center_top_y);
        push_verts(&mut water_bytes, &mesh.water, &mut min_y, &mut max_y, &mut center_top_y);
    })?;

    if !center_top_y.is_finite() {
        center_top_y = handle.sample_column(x, z).surface_y as f32;
    }
    if min_y == i32::MAX {
        min_y = -64;
        max_y = 128;
    }

    if let Some(parent) = out.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut f = std::fs::File::create(&out).map_err(|e| format!("create {}: {e}", out.display()))?;
    // Header: 36 bytes
    f.write_all(b"BM3D").map_err(|e| format!("write: {e}"))?;
    f.write_all(&1u32.to_le_bytes()).map_err(|e| format!("write: {e}"))?;
    f.write_all(&fx.to_le_bytes()).map_err(|e| format!("write: {e}"))?;
    f.write_all(&center_top_y.to_le_bytes()).map_err(|e| format!("write: {e}"))?;
    f.write_all(&fz.to_le_bytes()).map_err(|e| format!("write: {e}"))?;
    f.write_all(&opaque_verts.to_le_bytes()).map_err(|e| format!("write: {e}"))?;
    f.write_all(&water_verts.to_le_bytes()).map_err(|e| format!("write: {e}"))?;
    f.write_all(&min_y.to_le_bytes()).map_err(|e| format!("write: {e}"))?;
    f.write_all(&max_y.to_le_bytes()).map_err(|e| format!("write: {e}"))?;
    f.write_all(&opaque_bytes).map_err(|e| format!("write: {e}"))?;
    f.write_all(&water_bytes).map_err(|e| format!("write: {e}"))?;
    f.flush().map_err(|e| format!("flush: {e}"))?;

    println!(
        "{}",
        serde_json::to_string(&serde_json::json!({
            "seed": seed.to_string(),
            "focus_x": fx,
            "focus_y": center_top_y,
            "focus_z": fz,
            "chunks": stats.meshes,
            "opaque_verts": opaque_verts,
            "water_verts": water_verts,
            "min_y": min_y,
            "max_y": max_y,
            "bytes": 36 + opaque_bytes.len() + water_bytes.len(),
            "elapsed_ms": t0.elapsed().as_secs_f64() * 1000.0,
        }))
        .unwrap()
    );
    Ok(())
}
