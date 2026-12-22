//! `beichen-pregen` — pregenerate a Meetups arena bank with the live worldgen
//! driver (plan W10: the Rust replacement for `tools/arena_bank/arena_bank.py`).
//!
//! The export is `beichen_world::pregen::export_bank`, the one bank writer; its
//! module docs carry the cell geometry, the output layout, the manifests and the
//! reproducible `PhaseOrdered` decoration. This bin is its command line, and the
//! flags and output are unchanged.
//!
//! It never runs natural spawns. A pregenerated **survival** world uses the
//! server's own `/pregen` (`crates/server/src/command/pregen_cmds.rs`), which
//! walks chunks through the live `World`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use beichen_world::pregen::{export_bank, Args, DEFAULT_PREGEN_RADIUS_BLOCKS};
use mc_worldgen::chunkgen::cache::{GenTimingSnapshot, ProcessMemory};

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

fn usage() -> &'static str {
    concat!(
        "beichen-pregen — pregenerate a Meetups arena bank with the Rust worldgen driver\n",
        "(W10 replacement for tools/arena_bank/arena_bank.py)\n",
        "\n",
        "usage: beichen-pregen --seed <s> --cells <n> --out <dir> [--datapack <dir>]\n",
        "                   [--threads N] [--pregen-radius <blocks>]\n",
        "                   [--profile vanilla|turbo] [--salt <hex|u64|text>] [--overwrite]\n",
        "\n",
        "  --seed <s>        world seed (WorldGenSettings.seed written to level.dat)\n",
        "  --cells <n>       number of bank cells; cell i is column i % 24, row i / 24,\n",
        "                    centers on the 200-block grid (arena_bank.py geometry)\n",
        "  --out <dir>       output world dir (fails if non-empty unless --overwrite is passed);\n",
        "                    region files land at <dir>/dimensions/minecraft/overworld/region\n",
        "  --overwrite       allow deleting and replacing an existing non-empty --out dir\n",
        "                    (alias `--force`)\n",
        "  --datapack <path> datapack terrain pack(s): a pack directory (has pack.mcmeta),\n",
        "                    a `.zip` datapack archive, or a directory of packs (e.g. run/datapacks).\n",
        "                    Repeatable; later packs win per id (datapack priority order)\n",
        "  --threads N       generator threads (default: every core)\n",
        "  --profile <mode>  generation profile: `vanilla` (default, 100% exact Vanilla 26.4)\n",
        "                    or `turbo` (experimental fast approximation); alias `--engine`\n",
        "  --salt <value>    optional decoupled private seed salt (`0x...`, decimal u64, or\n",
        "                    passphrase); falls back to BEICHEN_WORLDGEN_SALT when omitted.\n",
        "                    Works identically with both `vanilla` and `turbo` profiles\n",
        "  --timing          opt-in generation timing + memory report (carver stage mean,\n",
        "                    local/shared cache hits, lock ns, prelim hits, maintain rounds,\n",
        "                    process memory before/after) printed as key=value lines to stderr;\n",
        "                    small reproducible runs: --cells 1 --threads 1 --timing\n",
        "  --timing-out <p>  write the timing report to <p> instead of stderr (implies --timing)\n",
        "  --pregen-radius <blocks>  play-area half-extent per cell (default 96);\n",
        "                    the generation rect adds the 7-chunk view margin",
    )
}

fn parse_args(argv: &[String]) -> Result<Args> {
    let mut seed: Option<i64> = None;
    let mut cells: Option<usize> = None;
    let mut out: Option<PathBuf> = None;
    let mut datapack: Vec<PathBuf> = Vec::new();
    let mut threads: Option<usize> = None;
    let mut pregen_radius: Option<i32> = None;
    let mut profile = mc_worldgen::WorldgenProfile::Vanilla;
    let mut explicit_salt: Option<String> = None;
    let mut overwrite = false;
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--seed" => {
                i += 1;
                seed = Some(
                    argv.get(i)
                        .ok_or_else(|| anyhow!("--seed needs an i64"))?
                        .parse()
                        .map_err(|e| anyhow!("--seed: {e}"))?,
                );
            }
            "--cells" => {
                i += 1;
                let n: usize = argv
                    .get(i)
                    .ok_or_else(|| anyhow!("--cells needs a count"))?
                    .parse()
                    .map_err(|e| anyhow!("--cells: {e}"))?;
                if n == 0 {
                    bail!("--cells must be >= 1");
                }
                cells = Some(n);
            }
            "--out" => {
                i += 1;
                out = Some(PathBuf::from(
                    argv.get(i).ok_or_else(|| anyhow!("--out needs a directory"))?,
                ));
            }
            "--datapack" => {
                i += 1;
                datapack.push(PathBuf::from(
                    argv.get(i).ok_or_else(|| anyhow!("--datapack needs a directory"))?,
                ));
            }
            "--threads" => {
                i += 1;
                let n: usize = argv
                    .get(i)
                    .ok_or_else(|| anyhow!("--threads needs a count"))?
                    .parse()
                    .map_err(|e| anyhow!("--threads: {e}"))?;
                if n == 0 {
                    bail!("--threads must be >= 1");
                }
                threads = Some(n);
            }
            "--pregen-radius" => {
                i += 1;
                let n: i32 = argv
                    .get(i)
                    .ok_or_else(|| anyhow!("--pregen-radius needs a block count"))?
                    .parse()
                    .map_err(|e| anyhow!("--pregen-radius: {e}"))?;
                if n <= 0 {
                    bail!("--pregen-radius must be >= 1");
                }
                pregen_radius = Some(n);
            }
            "--profile" | "--engine" => {
                i += 1;
                let raw = argv
                    .get(i)
                    .ok_or_else(|| anyhow!("--profile needs `vanilla` or `turbo`"))?;
                profile = mc_worldgen::WorldgenProfile::parse(raw)
                    .map_err(|e| anyhow!("--profile: {e}"))?;
            }
            "--salt" => {
                i += 1;
                let raw = argv
                    .get(i)
                    .ok_or_else(|| anyhow!("--salt needs a hex/u64/text value"))?;
                explicit_salt = Some(raw.clone());
            }
            "--overwrite" | "--force" => {
                overwrite = true;
            }
            "--help" | "-h" => {
                println!("{}", usage());
                std::process::exit(0);
            }
            other => bail!("unknown argument {other}\n\n{}", usage()),
        }
        i += 1;
    }
    let (Some(seed), Some(cells), Some(out)) = (seed, cells, out) else {
        bail!("--seed, --cells and --out are required\n\n{}", usage());
    };
    if let Some(dp) = datapack.iter().find(|d| !d.exists()) {
        bail!("--datapack {}: no such directory", dp.display());
    }
    Ok(Args {
        seed,
        cells,
        out,
        datapack,
        // A batch pregenerator has no tick thread to leave headroom for:
        // default to every core (the server's own `gen_threads` default of
        // `cores / 2` exists to keep the tick loop responsive).
        threads: threads.unwrap_or_else(|| {
            std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
        }),
        pregen_radius: pregen_radius.unwrap_or(DEFAULT_PREGEN_RADIUS_BLOCKS),
        worldgen_config: mc_worldgen::WorldgenConfig::new(
            profile,
            mc_worldgen::WorldgenConfig::resolve_salt(explicit_salt.as_deref()),
        ),
        overwrite,
    })
}

/// The bin-local `--timing` / `--timing-out` flags. They are stripped from
/// `argv` before [`parse_args`] sees it, so `beichen_world::pregen::Args`
/// (the shared export API) stays unchanged.
struct TimingCli {
    enabled: bool,
    out: Option<PathBuf>,
}

/// Splits the timing flags out of `argv`; everything else passes through
/// untouched (including `--help`, which `parse_args` handles).
fn extract_timing_flags(argv: &[String]) -> Result<(Vec<String>, TimingCli)> {
    let mut rest: Vec<String> = Vec::with_capacity(argv.len());
    let mut timing = TimingCli { enabled: false, out: None };
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--timing" => {
                timing.enabled = true;
            }
            "--timing-out" => {
                i += 1;
                let path = argv
                    .get(i)
                    .ok_or_else(|| anyhow!("--timing-out needs a file path"))?;
                timing.enabled = true;
                timing.out = Some(PathBuf::from(path));
            }
            other => rest.push(other.to_string()),
        }
        i += 1;
    }
    Ok((rest, timing))
}

/// The reproducible benchmark report: one `key=value` per line (stable
/// keys, diffable across runs). `timing` is the before/after counter diff
/// for exactly this export; memory figures are the process figures before
/// and after (the `GenCache` itself is dropped inside `export_bank`).
fn format_timing_report(
    wall: Duration,
    seed: i64,
    cells: usize,
    threads: usize,
    mem_before: &ProcessMemory,
    mem_after: &ProcessMemory,
    timing: &GenTimingSnapshot,
) -> String {
    let delta = |after: u64, before: u64| after as i128 - before as i128;
    format!(
        concat!(
            "timing.wall_ns={}\n",
            "run.seed={}\n",
            "run.cells={}\n",
            "run.threads={}\n",
            "timing.indexed_carver_targets={}\n",
            "timing.carver_source_positions={}\n",
            "timing.carver_biome_queries={}\n",
            "timing.reference_windows={}\n",
            "timing.start_entry_lookups={}\n",
            "timing.carver_stage_calls={}\n",
            "timing.carver_stage_ns={}\n",
            "timing.carver_stage_mean_ns={}\n",
            "timing.carver_local_hits={}\n",
            "timing.carver_local_misses={}\n",
            "timing.carver_shared_hits={}\n",
            "timing.carver_shared_builds={}\n",
            "timing.carver_shared_lock_ns={}\n",
            "timing.prelim_page_lookups={}\n",
            "timing.prelim_hits={}\n",
            "timing.prelim_misses={}\n",
            "timing.prelim_lock_ns={}\n",
            "timing.maintain_calls={}\n",
            "timing.maintain_ns={}\n",
            "memory.rss_before_bytes={}\n",
            "memory.rss_after_bytes={}\n",
            "memory.rss_delta_bytes={}\n",
            "memory.heap_in_use_before_bytes={}\n",
            "memory.heap_in_use_after_bytes={}\n",
            "memory.heap_in_use_delta_bytes={}\n",
            "memory.heap_free_before_bytes={}\n",
            "memory.heap_free_after_bytes={}\n",
            "memory.heap_mmapped_before_bytes={}\n",
            "memory.heap_mmapped_after_bytes={}\n",
        ),
        wall.as_nanos(),
        seed,
        cells,
        threads,
        timing.indexed_carver_targets,
        timing.carver_source_positions,
        timing.carver_biome_queries,
        timing.reference_windows,
        timing.start_entry_lookups,
        timing.carver_stage_calls,
        timing.carver_stage_ns,
        timing.carver_stage_mean_ns(),
        timing.carver_local_hits,
        timing.carver_local_misses,
        timing.carver_shared_hits,
        timing.carver_shared_builds,
        timing.carver_shared_lock_ns,
        timing.prelim_page_lookups,
        timing.prelim_hits,
        timing.prelim_misses,
        timing.prelim_lock_ns,
        timing.maintain_calls,
        timing.maintain_ns,
        mem_before.rss_bytes,
        mem_after.rss_bytes,
        delta(mem_after.rss_bytes, mem_before.rss_bytes),
        mem_before.heap_in_use,
        mem_after.heap_in_use,
        delta(mem_after.heap_in_use, mem_before.heap_in_use),
        mem_before.heap_free,
        mem_after.heap_free,
        mem_before.heap_mmapped,
        mem_after.heap_mmapped,
    )
}

#[cfg(all(target_os = "linux", feature = "mimalloc"))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> std::process::ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let (rest, timing) = match extract_timing_flags(&argv) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("beichen-pregen: {e:#}");
            return std::process::ExitCode::FAILURE;
        }
    };
    // The env opt-in (`BEICHEN_GEN_TIMING=1`) also turns the report on, so
    // a server-style pregen with the env set behaves like `--timing`.
    let report_on = timing.enabled || mc_worldgen::chunkgen::cache::timing_enabled();
    if timing.enabled {
        mc_worldgen::chunkgen::cache::set_timing_enabled(true);
        mc_worldgen::chunkgen::cache::reset_timing_counters();
    }
    let args = match parse_args(&rest) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("beichen-pregen: {e:#}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let (seed, cells, threads) = (args.seed, args.cells, args.threads);
    let timing_before = mc_worldgen::chunkgen::cache::timing_snapshot();
    let mem_before = mc_worldgen::chunkgen::cache::process_memory();
    let wall = Instant::now();
    let result = export_bank(args);
    if report_on {
        let report = format_timing_report(
            wall.elapsed(),
            seed,
            cells,
            threads,
            &mem_before,
            &mc_worldgen::chunkgen::cache::process_memory(),
            &mc_worldgen::chunkgen::cache::timing_snapshot().diff(&timing_before),
        );
        match &timing.out {
            Some(path) => {
                if let Err(e) = std::fs::write(path, &report) {
                    eprintln!("beichen-pregen: --timing-out {}: {e}", path.display());
                    return std::process::ExitCode::FAILURE;
                }
            }
            None => eprint!("{report}"),
        }
    }
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("beichen-pregen: {e:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod timing_cli_tests {
    use super::*;

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn no_timing_flags_pass_through_untouched() {
        let (rest, timing) = extract_timing_flags(&argv(&["--seed", "1", "--cells", "1", "--out", "x"]))
            .expect("extract");
        assert_eq!(rest, argv(&["--seed", "1", "--cells", "1", "--out", "x"]));
        assert!(!timing.enabled);
        assert!(timing.out.is_none());
    }

    #[test]
    fn timing_flag_is_stripped_and_enables() {
        let (rest, timing) =
            extract_timing_flags(&argv(&["--timing", "--seed", "1"])).expect("extract");
        assert_eq!(rest, argv(&["--seed", "1"]));
        assert!(timing.enabled);
        assert!(timing.out.is_none());
    }

    #[test]
    fn timing_out_implies_enabled_and_keeps_path() {
        let (rest, timing) =
            extract_timing_flags(&argv(&["--seed", "1", "--timing-out", "rep.txt", "--cells", "2"]))
                .expect("extract");
        assert_eq!(rest, argv(&["--seed", "1", "--cells", "2"]));
        assert!(timing.enabled);
        assert_eq!(timing.out, Some(PathBuf::from("rep.txt")));
    }

    #[test]
    fn timing_out_without_value_is_an_error() {
        assert!(extract_timing_flags(&argv(&["--timing-out"])).is_err());
    }

    #[test]
    fn stripped_argv_still_parses() {
        let (rest, _) = extract_timing_flags(&argv(&[
            "--timing", "--seed", "42", "--cells", "1", "--out", "some/out", "--threads", "1",
        ]))
        .expect("extract");
        let args = parse_args(&rest).expect("stripped argv parses as before");
        assert_eq!((args.seed, args.cells, args.threads), (42, 1, 1));
        assert_eq!(args.worldgen_config.profile, mc_worldgen::WorldgenProfile::Vanilla);
    }

    #[test]
    fn profile_and_salt_flags_parse_orthogonally() {
        let a = parse_args(&argv(&[
            "--seed", "1", "--cells", "1", "--out", "o", "--profile", "vanilla", "--salt", "uhc-2026",
        ]))
        .expect("vanilla + salt");
        assert_eq!(a.worldgen_config.profile, mc_worldgen::WorldgenProfile::Vanilla);
        assert!(a.worldgen_config.is_salted());
        assert_eq!(a.worldgen_config.seed_salt, mc_worldgen::WorldgenConfig::parse_salt("uhc-2026"));

        let b = parse_args(&argv(&[
            "--seed", "1", "--cells", "1", "--out", "o", "--profile", "turbo", "--salt", "0x0",
        ]))
        .expect("turbo + zero salt");
        assert_eq!(b.worldgen_config.profile, mc_worldgen::WorldgenProfile::Turbo);
        assert!(!b.worldgen_config.is_salted());
        assert!(!b.overwrite, "--overwrite must default to false");

        let c = parse_args(&argv(&[
            "--seed", "1", "--cells", "1", "--out", "o", "--overwrite",
        ]))
        .expect("overwrite flag");
        assert!(c.overwrite);
        let d = parse_args(&argv(&[
            "--seed", "1", "--cells", "1", "--out", "o", "--force",
        ]))
        .expect("force alias");
        assert!(d.overwrite);

        assert!(parse_args(&argv(&[
            "--seed", "1", "--cells", "1", "--out", "o", "--profile", "bogus",
        ])).is_err());
    }

    /// The report is stable `key=value` lines with computed deltas and the
    /// per-generation mean — the shape a small `--cells 1 --threads 1`
    /// benchmark diffs across runs.
    #[test]
    fn report_has_stable_keys_and_deltas() {
        let before = ProcessMemory {
            rss_bytes: 10_000,
            heap_in_use: 4_000,
            heap_free: 500,
            heap_mmapped: 64,
        };
        let after = ProcessMemory {
            rss_bytes: 13_500,
            heap_in_use: 3_000,
            heap_free: 900,
            heap_mmapped: 64,
        };
        let timing = GenTimingSnapshot {
            indexed_carver_targets: 4,
            carver_source_positions: 400,
            carver_biome_queries: 8,
            reference_windows: 5,
            start_entry_lookups: 321,
            carver_stage_calls: 4,
            carver_stage_ns: 800,
            carver_local_hits: 90,
            carver_local_misses: 10,
            carver_shared_hits: 10,
            carver_shared_builds: 0,
            carver_shared_lock_ns: 120,
            prelim_page_lookups: 11,
            prelim_hits: 70,
            prelim_misses: 30,
            prelim_lock_ns: 45,
            maintain_calls: 2,
            maintain_ns: 60,
        };
        let report = format_timing_report(
            Duration::from_nanos(123_456),
            -7,
            1,
            1,
            &before,
            &after,
            &timing,
        );
        for expected in [
            "timing.wall_ns=123456",
            "run.seed=-7",
            "run.cells=1",
            "timing.indexed_carver_targets=4",
            "timing.carver_source_positions=400",
            "timing.carver_biome_queries=8",
            "timing.reference_windows=5",
            "timing.start_entry_lookups=321",
            "timing.carver_stage_calls=4",
            "timing.carver_stage_mean_ns=200",
            "timing.carver_local_hits=90",
            "timing.carver_shared_builds=0",
            "timing.prelim_page_lookups=11",
            "timing.prelim_lock_ns=45",
            "timing.maintain_ns=60",
            "memory.rss_before_bytes=10000",
            "memory.rss_after_bytes=13500",
            "memory.rss_delta_bytes=3500",
            "memory.heap_in_use_delta_bytes=-1000",
            "memory.heap_free_after_bytes=900",
        ] {
            assert!(report.contains(expected), "report missing {expected:?}:\n{report}");
        }
    }
}
