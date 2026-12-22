//! Per-chunk feature-placement trace — the Rust half of the
//! `ChunkGenerator.applyBiomeDecoration` oracle.
//!
//! Enabled by `BEICHEN_WG_TRACE_DIR` (or [`set_dir`]): every chunk the
//! decoration pass runs writes one `chunk_<cx>_<cz>.txt` file with the same
//! line set the Java probe emits (`tools/worldgen-probe/trace/`):
//!
//! ```text
//! CHUNK cx=0 cz=0 seed=<decorationSeed> steps=<featureStepCount>
//! FEAT step=<step> idx=<position in the step list> id=<placed feature id> rng=<draw count>
//! P stage=<k> x=<> y=<> z=<> rng=<draw count>
//! ENDFEAT step=<step> idx=<position> placed=<0|1> rng=<draw count>
//! ENDCHUNK cx=0 cz=0 rng=<draw count>
//! ```
//!
//! `P` lines are the positions delivered to each placement stage `k`
//! (`k == 0` is the decoration origin entering the first modifier,
//! `k == placement.len()` is the position the feature itself is placed at),
//! logged at the moment vanilla's lazy `Stream.flatMap` chain would deliver
//! them — see `crates/worldgen/src/feature/placement.rs`.
//!
//! `rng` is vanilla's own running draw counter (`WorldgenRandom.count`,
//! `WorldgenRandom`), read at the log point; `-1` when the RNG
//! is not a `WorldgenRandom` (the decorated path always is).
//!
//! The trace is a *debug oracle*: it is written only when a directory is
//! configured, and the diff tool lives at
//! `tools/worldgen-probe/trace/diff-traces.py`.

use std::cell::{Cell, RefCell};
use std::fs;
use std::panic::Location;
use std::path::PathBuf;
use std::sync::{LazyLock, OnceLock};

use mc_data::math::BlockPos;

use std::sync::atomic::{AtomicU8, Ordering};

/// Fast path state for `enabled()`: 0 = uninitialized, 1 = disabled, 2 = enabled.
static ENABLED_FAST: AtomicU8 = AtomicU8::new(0);
/// Fast path state for `deep_armed()`: 0 = uninitialized, 1 = disabled, 2 = enabled.
static DEEP_FAST: AtomicU8 = AtomicU8::new(0);

/// Trace directory from `BEICHEN_WG_TRACE_DIR`; `None` = tracing off.
static ENV_DIR: LazyLock<Option<PathBuf>> =
    LazyLock::new(|| std::env::var_os("BEICHEN_WG_TRACE_DIR").map(PathBuf::from));

/// Programmatic override — [`set_dir`] wins over the env var.
static SET_DIR: OnceLock<PathBuf> = OnceLock::new();

fn dir() -> Option<&'static PathBuf> {
    SET_DIR.get().or(ENV_DIR.as_ref())
}

/// Configure the trace directory programmatically (wins over the env var
/// whenever it is set before the first traced chunk). Used by
/// `xtask worldgen-diff --feature-trace <dir>` — which also arms the deep
/// (`D`/`W`) plumbing so `BEICHEN_WG_TRACE_FEATURE`/`_CHUNKS` apply there.
pub fn set_dir(path: impl Into<PathBuf>) {
    let _ = SET_DIR.set(path.into());
    ENABLED_FAST.store(2, Ordering::Release);
    arm();
}

/// Whether a trace directory is configured.
#[inline(always)]
pub fn enabled() -> bool {
    match ENABLED_FAST.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = dir().is_some();
            let _ = ENABLED_FAST.compare_exchange(
                0,
                if on { 2 } else { 1 },
                Ordering::Release,
                Ordering::Relaxed,
            );
            on
        }
    }
}

struct ChunkTrace {
    cx: i32,
    cz: i32,
    lines: Vec<String>,
    /// Only `FEAT`..`ENDFEAT` windows log `P` lines: `PlacedFeature.place` is
    /// also reachable from structure placement (not decorated), which the
    /// probe class gates out with the same flag.
    in_feature: bool,
    /// Id of the current `FEAT` line (nested features never nest a FEAT).
    feature_id: Option<String>,
    /// `draw`/`write` lines enabled for this chunk (chunk filter matched).
    deep_chunk: bool,
}

thread_local! {
    static CURRENT: RefCell<Option<ChunkTrace>> = const { RefCell::new(None) };
}

/// `BEICHEN_WG_DEEP`: arm the `D`/`W` lines of the deep trace.
static ENV_DEEP: LazyLock<bool> = LazyLock::new(|| var_flag("BEICHEN_WG_DEEP"));

/// `BEICHEN_WG_DRAWS`: the per-draw `D` lines are opt-in (mirrors the Java
/// probe's `FeatureTrace.DRAWS`); `W` and placement lines do not need them.
static ENV_DRAWS: LazyLock<bool> = LazyLock::new(|| var_flag("BEICHEN_WG_DRAWS"));

/// `BEICHEN_WG_TRACE_FEATURE`: comma-separated id substrings; when set,
/// `D`/`W` lines are emitted only while the current FEAT id contains one of
/// them (empty/absent = every feature).
static DEEP_FEATURES: LazyLock<Vec<String>> = LazyLock::new(|| env_list("BEICHEN_WG_TRACE_FEATURE"));

/// `BEICHEN_WG_TRACE_CHUNKS`: comma-separated `cx,cz` pairs; when set,
/// `D`/`W` lines are emitted only inside those chunks (absent = every chunk).
static DEEP_CHUNKS: LazyLock<Vec<(i32, i32)>> = LazyLock::new(|| env_pairs("BEICHEN_WG_TRACE_CHUNKS"));

/// Set by [`set_dir`] because `xtask worldgen-diff --feature-trace` has no env.
static SET_DEEP: OnceLock<()> = OnceLock::new();

fn var_flag(key: &str) -> bool {
    matches!(
        std::env::var(key).as_deref(),
        Ok("1") | Ok("true") | Ok("yes")
    )
}

fn env_list(key: &str) -> Vec<String> {
    std::env::var(key)
        .ok()
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

fn env_pairs(key: &str) -> Vec<(i32, i32)> {
    std::env::var(key)
        .ok()
        .map(|raw| {
            raw.split(',')
                .filter_map(|pair| {
                    let (x, z) = pair.split_once(':')?;
                    Some((x.trim().parse().ok()?, z.trim().parse().ok()?))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Whether the deep (`D`/`W`) trace is armed at all.
#[inline(always)]
fn deep_armed() -> bool {
    match DEEP_FAST.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = *ENV_DEEP || SET_DEEP.get().is_some();
            let _ = DEEP_FAST.compare_exchange(
                0,
                if on { 2 } else { 1 },
                Ordering::Release,
                Ordering::Relaxed,
            );
            on
        }
    }
}

/// Whether the deep trace should log for the running feature of this chunk.
#[inline(always)]
pub(crate) fn deep() -> bool {
    if !deep_armed() {
        return false;
    }
    deep_slow()
}

#[cold]
fn deep_slow() -> bool {
    CURRENT.with(|c| {
        let c = c.borrow();
        let Some(t) = c.as_ref() else { return false };
        if !t.deep_chunk || !t.in_feature {
            return false;
        }
        let Some(id) = t.feature_id.as_deref() else {
            return false;
        };
        DEEP_FEATURES.is_empty() || DEEP_FEATURES.iter().any(|f| id.contains(f.as_str()))
    })
}

// The `WorldgenRandom.count` of the last draw (`-1` before the first one).
// `write` has no RNG at hand; vanilla reads the shared `WorldgenRandom` there
// (`FeatureTrace.write`), so this mirrors the Java side.
thread_local! {
    static LAST_COUNT: Cell<i32> = const { Cell::new(-1) };
}

/// The `WorldgenRandom` draw hook — one `D` line per raw draw, installed by
/// [`arm`] and fired from `mc_random::WorldgenRandom::next` (the same place
/// the Java probe patches `WorldgenRandom`).
fn on_draw(bits: u32, value: i32, count: i32) {
    LAST_COUNT.with(|c| c.set(count));
    if !*ENV_DRAWS || !deep() {
        return;
    }
    let at = match mc_random::site() {
        Some((file, line)) => format!("{file}:{line}"),
        None => "<unknown>".to_string(),
    };
    CURRENT.with(|c| {
        let mut c = c.borrow_mut();
        let Some(t) = c.as_mut() else { return };
        if !t.in_feature {
            return;
        }
        t.lines
            .push(format!("D bits={bits} value={value} rng={count} at={at}"));
    });
}

/// Install the `D`/`W` plumbing: the `mc_random` draw hook and the deep flag.
pub fn arm() {
    let _ = SET_DEEP.set(());
    DEEP_FAST.store(2, Ordering::Release);
    mc_random::set_draw_hook(on_draw);
}

/// Record the feature call site of the current draw (`#[track_caller]` in
/// `FeatureRng`); `mc_random::WorldgenRandom::next` reads it back in `on_draw`.
#[inline]
#[track_caller]
pub fn note_site(site: &'static Location<'static>) {
    mc_random::note_site(site);
}

/// `FeatureTrace.write` — one `W` line per `setBlock` write attempt of the
/// running feature (including its nested features). `state_name` uses the same
/// `minecraft:id[k=v,...]` (sorted) shape as the Java probe.
#[inline]
#[track_caller]
pub fn write_state(pos: BlockPos, state: mc_data::block::BlockState) {
    if !deep() {
        return;
    }
    write(pos, &state_name(state));
}

#[track_caller]
pub fn write(pos: BlockPos, state_name: &str) {
    if !deep() {
        return;
    }
    let count = LAST_COUNT.with(|c| c.get());
    let at = format!("{}:{}", Location::caller().file(), Location::caller().line());
    CURRENT.with(|c| {
        let mut c = c.borrow_mut();
        let Some(t) = c.as_mut() else { return };
        if !t.in_feature {
            return;
        }
        t.lines.push(format!(
            "W x={} y={} z={} b={state_name} rng={count} at={at}",
            pos.x, pos.y, pos.z
        ));
    });
}

/// `minecraft:id[prop=v,...]` with the properties sorted by name — the shared
/// shape `diff-traces.py` compares for `W` lines.
pub fn state_name(state: mc_data::block::BlockState) -> String {
    let mut props: Vec<String> = state
        .properties()
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    props.sort();
    let name = state.block().name();
    if props.is_empty() {
        name.to_string()
    } else {
        format!("{name}[{}]", props.join(","))
    }
}

/// `FeatureTrace.beginChunk` — start tracing the decoration of one chunk.
pub fn begin_chunk(cx: i32, cz: i32, decoration_seed: i64, steps: usize) {
    if !enabled() {
        return;
    }
    if deep_armed() {
        arm();
    }
    CURRENT.with(|c| {
        *c.borrow_mut() = Some(ChunkTrace {
            cx,
            cz,
            lines: Vec::with_capacity(4096),
            in_feature: false,
            feature_id: None,
            deep_chunk: deep_chunk_matches(cx, cz),
        });
        // Process-wide start order of decorations: the live server's claim order, which a replay can follow.
        static DECORATE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = DECORATE_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        push(&format!(
            "CHUNK cx={cx} cz={cz} seed={decoration_seed} steps={steps} seq={seq}"
        ));
    });
}

fn deep_chunk_matches(cx: i32, cz: i32) -> bool {
    DEEP_CHUNKS.is_empty() || DEEP_CHUNKS.contains(&(cx, cz))
}

/// `FeatureTrace.beginFeature`.
pub fn begin_feature(step: i32, index: u32, id: &str, rng: i32) {
    if !enabled() {
        return;
    }
    CURRENT.with(|c| {
        let mut c = c.borrow_mut();
        let Some(t) = c.as_mut() else { return };
        t.in_feature = true;
        t.feature_id = Some(id.to_string());
        t.lines
            .push(format!("FEAT step={step} idx={index} id={id} rng={rng}"));
    });
}

/// `FeatureTrace.endFeature`.
pub fn end_feature(step: i32, index: u32, placed: bool, rng: i32) {
    if !enabled() {
        return;
    }
    CURRENT.with(|c| {
        let mut c = c.borrow_mut();
        let Some(t) = c.as_mut() else { return };
        t.in_feature = false;
        t.feature_id = None;
        t.lines.push(format!(
            "ENDFEAT step={step} idx={index} placed={} rng={rng}",
            placed as u8
        ));
    });
}

/// `FeatureTrace.foliage` — the tree decorator context's `leaves`/`logs` sets
/// in iteration order, one `FOL` line appended to `<dir>/foliage.txt`.
///
/// The Java oracle writes the same line (`FeatureTrace.foliage`,
/// the Java reference feature trace output),
/// so the two files diff directly. Only deep-traced chunks log.
pub fn foliage(origin: BlockPos, rng: i32, leaves: &[BlockPos], logs: &[BlockPos]) {
    if !deep() {
        return;
    }
    let Some(dir) = dir() else { return };
    let mut sb = String::new();
    use std::fmt::Write;
    let _ = write!(
        sb,
        "FOL origin={},{},{} rng={rng} leaves={} logs={} leaf={{",
        origin.x,
        origin.y,
        origin.z,
        leaves.len(),
        logs.len()
    );
    for (i, pos) in leaves.iter().enumerate() {
        if i > 0 {
            sb.push(';');
        }
        let _ = write!(sb, "{},{},{}", pos.x, pos.y, pos.z);
    }
    sb.push_str("} log={");
    for (i, pos) in logs.iter().enumerate() {
        if i > 0 {
            sb.push(';');
        }
        let _ = write!(sb, "{},{},{}", pos.x, pos.y, pos.z);
    }
    sb.push('}');
    sb.push('\n');
    let path = dir.join("foliage.txt");
    let _ = std::fs::create_dir_all(dir);
    use std::io::Write as _;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all(sb.as_bytes());
    }
}

/// `FeatureTrace.beginStructure` — opens the deep `D`/`W` gate for a structure
/// start's `placeInChunk` (no `FEAT` line; see the Java logger).
pub fn begin_structure(id: &str) {
    if !enabled() {
        return;
    }
    CURRENT.with(|c| {
        let mut c = c.borrow_mut();
        let Some(t) = c.as_mut() else { return };
        t.in_feature = true;
        t.feature_id = Some(id.to_string());
    });
}

/// `FeatureTrace.endStructure`.
pub fn end_structure() {
    if !enabled() {
        return;
    }
    CURRENT.with(|c| {
        let mut c = c.borrow_mut();
        let Some(t) = c.as_mut() else { return };
        t.in_feature = false;
        t.feature_id = None;
    });
}

/// `I` line — one `StructurePiece.isInterior` decision inside the deep
/// structure scope (mirrors `FeatureTrace.interior`): position, the
/// OCEAN_FLOOR_WG height read (`i32::MIN` outside the chunk) and the result.
pub fn interior(pos: BlockPos, height: i32, result: bool) {
    if !deep() {
        return;
    }
    CURRENT.with(|c| {
        let mut c = c.borrow_mut();
        let Some(t) = c.as_mut() else { return };
        if !t.in_feature {
            return;
        }
        t.lines.push(format!(
            "I x={} y={} z={} hm={height} r={}",
            pos.x, pos.y, pos.z, result as u8
        ));
    });
}

/// `SP` / `SB` lines — a structure start's piece count and each piece's box, inside the deep structure scope
/// (`StructureStart.placeInChunk`, `StructureStart`). Deep trace only.
pub fn structure_piece(text: impl FnOnce() -> String) {
    if !deep() {
        return;
    }
    CURRENT.with(|c| {
        let mut c = c.borrow_mut();
        let Some(t) = c.as_mut() else { return };
        if !t.in_feature {
            return;
        }
        t.lines.push(text());
    });
}

/// `FeatureTrace.position` — one placement-modifier stage output.
pub fn position(stage: i32, pos: BlockPos, rng: i32) {
    if !enabled() {
        return;
    }
    CURRENT.with(|c| {
        let mut c = c.borrow_mut();
        let Some(t) = c.as_mut() else { return };
        if !t.in_feature {
            return;
        }
        t.lines.push(format!(
            "P stage={stage} x={} y={} z={} rng={rng}",
            pos.x, pos.y, pos.z
        ));
    });
}

/// `FeatureTrace.end_chunk` — flush the chunk's trace to
/// `<dir>/chunk_<cx>_<cz>.txt`.
pub fn end_chunk(rng: i32) {
    if !enabled() {
        return;
    }
    CURRENT.with(|c| {
        let taken = c.borrow_mut().take();
        let Some(mut t) = taken else { return };
        let Some(dir) = dir() else { return };
        t.lines
            .push(format!("ENDCHUNK cx={} cz={} rng={rng}", t.cx, t.cz));
        if let Err(e) = fs::create_dir_all(dir) {
            eprintln!("wg-trace: create {}: {e}", dir.display());
            return;
        }
        let path = dir.join(format!("chunk_{}_{}.txt", t.cx, t.cz));
        let mut text = t.lines.join("\n");
        text.push('\n');
        if let Err(e) = fs::write(&path, text) {
            eprintln!("wg-trace: write {}: {e}", path.display());
        }
    });
}

fn push(line: &str) {
    CURRENT.with(|c| {
        if let Some(t) = c.borrow_mut().as_mut() {
            t.lines.push(line.to_string());
        }
    });
}
