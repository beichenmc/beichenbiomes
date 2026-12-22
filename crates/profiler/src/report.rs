//! The `beichen-profile/1` report model, tree aggregation and the three
//! writers: JSON ([`write_json`]), Markdown for agents ([`write_markdown`],
//! capped at 400 lines) and the self-contained HTML viewer
//! ([`write_html`]). [`report_input_from_json`] reads a written
//! `beichen-profile/1` JSON back into a [`ReportInput`] so the Markdown/HTML
//! presentation can be regenerated from the raw JSON without a new capture;
//! the JSON writer itself is unchanged and stays the raw record.
//!
//! Sampling is wall-clock: the timer signals every selected thread every
//! `interval_us`, parked threads included, so `samples * interval` is
//! *sampled wall time* per thread — never CPU time. Under `--thread all`
//! most sampled wall is workers parked in `syscall`/`futex`/`epoll_wait`.
//! The Markdown report therefore leads with the active tick work (the
//! `Server::tick` subtree of the tick thread, with fallbacks when that frame
//! is absent) and keeps the all-thread view in the Threads table, the raw
//! JSON and the viewer's thread selector.
//!
//! ```text
//! { "format": "beichen-profile/1",
//!   "meta": { id, server_sha, mc_version, started_utc, duration_ms, interval_us,
//!             threads: "tick"|"all", only_ticks_over_ms, comment, players, entities,
//!             chunks_loaded, view_distance, simulation_distance, base,
//!             plugins: [{name, wasm_bytes}], host: {cpu_model, cores, mem_total_mb},
//!             rss_mb, symbols: "dwarf"|"symtab"|"none", dropped_samples,
//!             truncated_stacks_pct },
//!   "tps": {s1, s5, m1}, "mspt": {min, median, p95, p99, max, mean},
//!   "ticks": [[tick_no, wall_us, cpu_us, players], …],            // cap 72000
//!   "phases": [{id, name, wall_ms_avg, wall_ms_max, cpu_ms_avg, blocked_ms_avg, pct}],
//!   "spikes": [{tick, wall_ms, cpu_ms, runq_ms, blocked_ms, dominant_phase,
//!               phases: {name: ms}, players, entities, pending_io, tree}],   // worst 32
//!   "plugins": [{name, calls, guest_cpu_ms, guest_wall_ms, host_ms,
//!                by_entry: [{entry, calls, guest_ms}],
//!                by_import: [{import, calls, ms}]}],
//!   "strings": [frame names], "frame_source": [source index per string],
//!   "sources": [source names],
//!   "threads": [{name, tid, samples, tree}] }
//! tree node = [string_index, self_samples, total_samples, [children sorted by total desc]]
//! ```
//!
//! Source of a frame: `plugin:<name>` for JIT frames of that plugin's
//! component; else the crate (text before the first `::` of the demangled
//! symbol); else `native:<mapped file name>`.

use std::collections::HashMap;
use std::io::{self, Write};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Report format tag emitted as the top-level `format` key.
pub const FORMAT: &str = "beichen-profile/1";

/// Cap of the `ticks` array (the most recent ticks win).
const TICKS_CAP: usize = 72_000;
/// Slowest ticks kept in `spikes`.
const SPIKES_CAP: usize = 32;
/// Markdown report line budget.
const MARKDOWN_CAP: usize = 400;

/// One symbolized stack frame (a sampled PC or one of its inlined callers).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    /// Demangled function name (or `module+0xoffset` fallback).
    pub name: String,
    /// Source bucket: `plugin:<name>`, a crate name, or `native:<file>`.
    pub source: String,
}

/// One node of a call tree. `self_samples` counts samples whose stack ends at
/// this node; `total_samples` counts every sample passing through it.
/// `children` are sorted by `total_samples` descending.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Node {
    pub name: String,
    pub source: String,
    pub self_samples: u64,
    pub total_samples: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Node>,
}

/// An aggregated call tree — a forest whose roots are the outermost frames
/// of the sampled stacks.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FrameTree {
    pub roots: Vec<Node>,
    /// Total samples that went into the tree.
    pub total: u64,
}

impl FrameTree {
    /// Sum of `self_samples` of every node carrying `name` (or `source`).
    pub fn self_samples_of(&self, name: &str) -> u64 {
        fn walk(n: &Node, name: &str) -> u64 {
            n.children.iter().map(|c| walk(c, name)).sum::<u64>()
                + if n.name == name || n.source == name {
                    n.self_samples
                } else {
                    0
                }
        }
        self.roots.iter().map(|n| walk(n, name)).sum()
    }
}

/// Per-thread aggregated profile.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ThreadProfile {
    pub name: String,
    pub tid: u64,
    pub samples: u64,
    pub tree: FrameTree,
}

/// One of the 32 longest ticks of the session, with its sampled stacks.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SlowTick {
    pub tick: u64,
    pub wall_ns: u64,
    pub tree: FrameTree,
}

/// How frames were resolved — reported as `meta.symbols`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Symbols {
    /// DWARF line/function info (addr2line).
    #[default]
    Dwarf,
    /// ELF symbol table or perf-map names only.
    Symtab,
    /// Nothing resolved — `module+0xoffset` strings.
    None,
}

impl Symbols {
    /// JSON value (`"dwarf"` | `"symtab"` | `"none"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Symbols::Dwarf => "dwarf",
            Symbols::Symtab => "symtab",
            Symbols::None => "none",
        }
    }
}

/// What the sampler hands to symbolization and aggregation.
///
/// `stacks` are distinct stacks (PCs callee-first) with their sample counts;
/// `per_tick` is only filled for the tick thread and feeds the 32-longest-tick
/// table. All counters are raw counts.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SampleSet {
    pub stacks: Vec<(Vec<u64>, u64)>,
    pub per_tick: HashMap<u64, Vec<(Vec<u64>, u64)>>,
    pub samples: u64,
    /// Samples that hit a full ring and were discarded by the handler.
    pub dropped: u64,
    /// Stacks that reached `max_frames` while frames were still chained.
    pub truncated_stacks: u64,
}

/// The finished session, ready to feed [`ReportInput::profile`].
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Profile {
    pub threads: Vec<ThreadProfile>,
    /// Longest ticks of the session (≤ 32, longest first) with their trees.
    pub slow_ticks: Vec<SlowTick>,
    pub dropped_samples: u64,
    /// Percentage of stacks truncated at `max_frames`.
    pub truncated_stacks_pct: f64,
    /// How frames were resolved across the whole profile.
    pub symbols: Symbols,
    pub interval_us: u32,
    /// Session start, unix epoch milliseconds.
    pub started_ms: i64,
    pub duration_ms: u64,
}

impl Profile {
    /// The thread named `tick`, or the most-sampled thread as fallback.
    pub fn tick_thread(&self) -> Option<&ThreadProfile> {
        self.threads
            .iter()
            .find(|t| t.name == "tick")
            .or_else(|| self.threads.iter().max_by_key(|t| t.samples))
    }
}

/// `meta.host`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HostMeta {
    pub cpu_model: String,
    pub cores: u32,
    pub mem_total_mb: u64,
}

/// `meta.plugins[]`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PluginMeta {
    pub name: String,
    pub wasm_bytes: u64,
}

/// `meta` — the caller fills every field; `symbols`, `dropped_samples` and
/// `truncated_stacks_pct` normally come from [`Profile`].
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Meta {
    pub id: String,
    pub server_sha: String,
    pub mc_version: String,
    pub started_utc: String,
    pub duration_ms: u64,
    pub interval_us: u32,
    /// `"tick"` or `"all"`.
    pub threads: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only_ticks_over_ms: Option<u32>,
    pub comment: String,
    pub players: u32,
    pub entities: u32,
    pub chunks_loaded: u32,
    pub view_distance: u32,
    pub simulation_distance: u32,
    pub base: String,
    pub plugins: Vec<PluginMeta>,
    pub host: HostMeta,
    pub rss_mb: u64,
    /// `"dwarf"` | `"symtab"` | `"none"`.
    pub symbols: String,
    pub dropped_samples: u64,
    pub truncated_stacks_pct: f64,
}

/// `phases[]`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PhaseRec {
    pub id: u32,
    pub name: String,
    pub wall_ms_avg: f64,
    pub wall_ms_max: f64,
    pub cpu_ms_avg: f64,
    pub blocked_ms_avg: f64,
    /// Percentage of the measured tick.
    pub pct: f64,
}

/// `spikes[]` — one entry per one of the worst 32 ticks.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SpikeRec {
    pub tick: u64,
    pub wall_ms: f64,
    pub cpu_ms: f64,
    /// Run-queue wait of the tick thread, ms.
    pub runq_ms: f64,
    /// Off-CPU blocked time, ms.
    pub blocked_ms: f64,
    pub dominant_phase: String,
    /// Phase name → ms for that tick.
    pub phases: HashMap<String, f64>,
    pub players: u32,
    pub entities: u32,
    pub pending_io: u64,
    /// Sampled stacks of that tick (`slow_ticks` entry), when sampled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<FrameTree>,
}

/// `plugins[].by_entry[]` — host→guest calls.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EntryRec {
    pub entry: String,
    pub calls: u64,
    pub guest_ms: f64,
}

/// `plugins[].by_import[]` — guest→host calls.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ImportRec {
    pub import: String,
    pub calls: u64,
    pub ms: f64,
}

/// `plugins[]` — per-plugin cost accounting.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PluginRec {
    pub name: String,
    pub calls: u64,
    pub guest_cpu_ms: f64,
    pub guest_wall_ms: f64,
    pub host_ms: f64,
    pub by_entry: Vec<EntryRec>,
    pub by_import: Vec<ImportRec>,
}

/// Everything a writer needs. `profile` comes from [`Session::snapshot`]/[`Session::stop`]
/// (crate-local paths only; see `sampler`), the rest is server-side data.
///
/// [`Session::snapshot`]: crate::Session::snapshot
/// [`Session::stop`]: crate::Session::stop
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ReportInput {
    pub profile: Profile,
    pub meta: Meta,
    /// `[tick_no, wall_us, cpu_us, players]` per tick; capped to the last 72 000.
    pub ticks: Vec<(u64, u64, u64, u32)>,
    pub phases: Vec<PhaseRec>,
    /// Worst 32 ticks, worst first.
    pub spikes: Vec<SpikeRec>,
    pub plugins: Vec<PluginRec>,
    /// Phase id → name legend used for `Tags.phase` values in sampled stacks.
    pub phase_names: Vec<String>,
}

// ---------------------------------------------------------------------------
// Tree aggregation
// ---------------------------------------------------------------------------

/// Aggregate distinct stacks into a [`FrameTree`].
///
/// Each entry is `(frames, count)` with `frames[0]` the innermost (leaf)
/// frame — the order PCs arrive from the sampler. Stacks sharing a root path
/// merge; `self_samples` is credited on the leaf node of each stack.
/// Children come out sorted by `total_samples` descending.
pub fn build_tree(stacks: &[(Vec<Frame>, u64)]) -> FrameTree {
    struct Build {
        name: String,
        source: String,
        self_: u64,
        total: u64,
        children: Vec<Build>,
    }
    fn insert(nodes: &mut Vec<Build>, frames: &[Frame], count: u64) {
        let Some(frame) = frames.last() else { return };
        let idx = match nodes
            .iter()
            .position(|n| n.name == frame.name && n.source == frame.source)
        {
            Some(i) => i,
            None => {
                nodes.push(Build {
                    name: frame.name.clone(),
                    source: frame.source.clone(),
                    self_: 0,
                    total: 0,
                    children: Vec::new(),
                });
                nodes.len() - 1
            }
        };
        let node = &mut nodes[idx];
        node.total += count;
        if frames.len() == 1 {
            node.self_ += count;
        } else {
            insert(&mut node.children, &frames[..frames.len() - 1], count);
        }
    }
    fn finish(b: Build) -> Node {
        let mut children: Vec<Node> = b.children.into_iter().map(finish).collect();
        children.sort_by(|a, b2| b2.total_samples.cmp(&a.total_samples));
        Node {
            name: b.name,
            source: b.source,
            self_samples: b.self_,
            total_samples: b.total,
            children,
        }
    }

    let mut roots: Vec<Build> = Vec::new();
    let mut total = 0;
    for (frames, count) in stacks {
        total += count;
        insert(&mut roots, frames, *count);
    }
    FrameTree {
        roots: roots.into_iter().map(finish).collect(),
        total,
    }
}

/// Aggregate one [`SampleSet`] into a `(tree, slow_ticks)` pair: `resolve`
/// maps each distinct PC to its symbolized frames (usually one; more when
/// DWARF inline expansion is wanted, innermost first). `ticks` are the
/// finished ticks keyed by tick number with their wall time; the 32 longest
/// keep their trees.
pub fn aggregate(
    set: &SampleSet,
    tick_walls: &HashMap<u64, u64>,
    mut resolve: impl FnMut(u64) -> Vec<Frame>,
) -> (FrameTree, Vec<SlowTick>) {
    let resolved: Vec<(Vec<Frame>, u64)> = set
        .stacks
        .iter()
        .map(|(pcs, count)| (pcs.iter().flat_map(|&pc| resolve(pc)).collect(), *count))
        .collect();
    let tree = build_tree(&resolved);

    let mut ticks: Vec<(u64, u64, &Vec<(Vec<u64>, u64)>)> = set
        .per_tick
        .iter()
        .map(|(t, stacks)| (*t, tick_walls.get(t).copied().unwrap_or(0), stacks))
        .collect();
    ticks.sort_by(|a, b| b.1.cmp(&a.1));
    ticks.truncate(SPIKES_CAP);
    let slow_ticks = ticks
        .into_iter()
        .map(|(tick, wall_ns, stacks)| {
            let resolved: Vec<(Vec<Frame>, u64)> = stacks
                .iter()
                .map(|(pcs, count)| (pcs.iter().flat_map(|&pc| resolve(pc)).collect(), *count))
                .collect();
            SlowTick {
                tick,
                wall_ns,
                tree: build_tree(&resolved),
            }
        })
        .collect();
    (tree, slow_ticks)
}

// ---------------------------------------------------------------------------
// Statistics
// ---------------------------------------------------------------------------

fn percentile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let rank = q / 100.0 * (sorted.len() - 1) as f64;
    let lo = rank.floor() as usize;
    let hi = rank.ceil() as usize;
    sorted[lo] + (sorted[hi] - sorted[lo]) * (rank - lo as f64)
}

/// (min, median, p95, p99, max, mean) in milliseconds.
fn mspt_stats(walls_ns: &mut [u64]) -> [f64; 6] {
    if walls_ns.is_empty() {
        return [0.0; 6];
    }
    walls_ns.sort_unstable();
    let ms: Vec<f64> = walls_ns.iter().map(|&w| w as f64 / 1e6).collect();
    let mean = ms.iter().sum::<f64>() / ms.len() as f64;
    [
        ms[0],
        percentile(&ms, 50.0),
        percentile(&ms, 95.0),
        percentile(&ms, 99.0),
        ms[ms.len() - 1],
        mean,
    ]
}

/// TPS from a mean tick wall time — capped at 20 like the vanilla readout.
fn tps_from_mean_ms(mean_ms: f64) -> f64 {
    if mean_ms <= 0.0 {
        return 20.0;
    }
    (1000.0 / mean_ms).min(20.0)
}

/// Rolling TPS over the last `n` ticks.
fn tps_window(ticks: &[(u64, u64, u64, u32)], n: usize) -> f64 {
    let start = ticks.len().saturating_sub(n);
    let slice = &ticks[start..];
    if slice.is_empty() {
        return 20.0;
    }
    let mean_us = slice.iter().map(|t| t.1 as f64).sum::<f64>() / slice.len() as f64;
    tps_from_mean_ms(mean_us / 1000.0)
}

fn fmt2(x: f64) -> String {
    format!("{x:.2}")
}

// ---------------------------------------------------------------------------
// JSON writer
// ---------------------------------------------------------------------------

/// Interns frame names and source names into the `strings` / `sources` /
/// `frame_source` tables.
struct Interner<'a> {
    strings: Vec<&'a str>,
    index: HashMap<&'a str, u32>,
    sources: Vec<String>,
    source_index: HashMap<String, u32>,
    frame_source: Vec<u32>,
}

impl<'a> Interner<'a> {
    fn new() -> Self {
        Interner {
            strings: Vec::new(),
            index: HashMap::new(),
            sources: Vec::new(),
            source_index: HashMap::new(),
            frame_source: Vec::new(),
        }
    }

    fn source(&mut self, s: &str) -> u32 {
        if let Some(&i) = self.source_index.get(s) {
            return i;
        }
        let i = self.sources.len() as u32;
        self.sources.push(s.to_string());
        self.source_index.insert(s.to_string(), i);
        i
    }

    fn name(&mut self, name: &'a str, source: &str) -> u32 {
        let si = self.source(source);
        if let Some(&i) = self.index.get(name) {
            return i;
        }
        let i = self.strings.len() as u32;
        self.strings.push(name);
        self.index.insert(name, i);
        self.frame_source.push(si);
        i
    }
}

fn node_json<'a>(node: &'a Node, intern: &mut Interner<'a>) -> Value {
    let idx = intern.name(&node.name, &node.source);
    let children: Vec<Value> = node.children.iter().map(|c| node_json(c, intern)).collect();
    json!([idx, node.self_samples, node.total_samples, children])
}

fn tree_json<'a>(tree: &'a FrameTree, intern: &mut Interner<'a>) -> Value {
    Value::Array(tree.roots.iter().map(|n| node_json(n, intern)).collect())
}

/// Serialize `input` as `beichen-profile/1` JSON.
pub fn write_json(input: &ReportInput, w: &mut dyn Write) -> io::Result<()> {
    let mut intern = Interner::new();

    let threads: Vec<Value> = input
        .profile
        .threads
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "tid": t.tid,
                "samples": t.samples,
                "tree": tree_json(&t.tree, &mut intern),
            })
        })
        .collect();

    let spikes: Vec<Value> = input
        .spikes
        .iter()
        .map(|s| {
            json!({
                "tick": s.tick,
                "wall_ms": s.wall_ms,
                "cpu_ms": s.cpu_ms,
                "runq_ms": s.runq_ms,
                "blocked_ms": s.blocked_ms,
                "dominant_phase": s.dominant_phase,
                "phases": s.phases,
                "players": s.players,
                "entities": s.entities,
                "pending_io": s.pending_io,
                "tree": s.tree.as_ref().map(|t| tree_json(t, &mut intern)).unwrap_or(Value::Null),
            })
        })
        .collect();

    let ticks_start = input.ticks.len().saturating_sub(TICKS_CAP);
    let ticks: Vec<Value> = input.ticks[ticks_start..]
        .iter()
        .map(|t| json!([t.0, t.1, t.2, t.3]))
        .collect();

    let mut walls: Vec<u64> = input.ticks.iter().map(|t| t.1 * 1000).collect();
    let [min, median, p95, p99, max, mean] = mspt_stats(&mut walls);

    let phases: Vec<Value> = input
        .phases
        .iter()
        .map(|p| {
            json!({
                "id": p.id,
                "name": p.name,
                "wall_ms_avg": p.wall_ms_avg,
                "wall_ms_max": p.wall_ms_max,
                "cpu_ms_avg": p.cpu_ms_avg,
                "blocked_ms_avg": p.blocked_ms_avg,
                "pct": p.pct,
            })
        })
        .collect();

    let plugins: Vec<Value> = input
        .plugins
        .iter()
        .map(|p| {
            json!({
                "name": p.name,
                "calls": p.calls,
                "guest_cpu_ms": p.guest_cpu_ms,
                "guest_wall_ms": p.guest_wall_ms,
                "host_ms": p.host_ms,
                "by_entry": p.by_entry.iter().map(|e| json!({
                    "entry": e.entry, "calls": e.calls, "guest_ms": e.guest_ms
                })).collect::<Vec<_>>(),
                "by_import": p.by_import.iter().map(|e| json!({
                    "import": e.import, "calls": e.calls, "ms": e.ms
                })).collect::<Vec<_>>(),
            })
        })
        .collect();

    let out = json!({
        "format": FORMAT,
        "meta": input.meta,
        "tps": {
            "s1": tps_window(&input.ticks, 20),
            "s5": tps_window(&input.ticks, 100),
            "m1": tps_window(&input.ticks, 1200),
        },
        "mspt": {
            "min": min, "median": median, "p95": p95,
            "p99": p99, "max": max, "mean": mean,
        },
        "ticks": ticks,
        "phases": phases,
        "spikes": spikes,
        "plugins": plugins,
        "strings": intern.strings,
        "frame_source": intern.frame_source,
        "sources": intern.sources,
        "threads": threads,
        "phase_names": input.phase_names,
    });
    serde_json::to_writer(&mut *w, &out).map_err(io::Error::other)
}

// ---------------------------------------------------------------------------
// JSON reader (regenerate presentations from a raw profile)
// ---------------------------------------------------------------------------

fn profile_json_err(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

/// De-intern one `[string_index, self, total, children]` node.
fn node_from_json(
    v: &Value,
    strings: &[String],
    frame_source: &[u32],
    sources: &[String],
) -> io::Result<Node> {
    let arr = v
        .as_array()
        .ok_or_else(|| profile_json_err("profile tree node is not an array"))?;
    if arr.len() < 4 {
        return Err(profile_json_err("profile tree node has fewer than 4 fields"));
    }
    let idx = arr[0]
        .as_u64()
        .ok_or_else(|| profile_json_err("profile tree node has no string index"))? as usize;
    let name = strings
        .get(idx)
        .ok_or_else(|| profile_json_err(format!("string index {idx} out of range")))?
        .clone();
    let source = frame_source
        .get(idx)
        .and_then(|&si| sources.get(si as usize))
        .cloned()
        .unwrap_or_default();
    let mut children = Vec::new();
    if let Some(kids) = arr[3].as_array() {
        for k in kids {
            children.push(node_from_json(k, strings, frame_source, sources)?);
        }
    }
    Ok(Node {
        name,
        source,
        self_samples: arr[1].as_u64().unwrap_or(0),
        total_samples: arr[2].as_u64().unwrap_or(0),
        children,
    })
}

fn tree_from_json(
    v: &Value,
    strings: &[String],
    frame_source: &[u32],
    sources: &[String],
) -> io::Result<FrameTree> {
    let mut roots = Vec::new();
    if let Some(arr) = v.as_array() {
        for n in arr {
            roots.push(node_from_json(n, strings, frame_source, sources)?);
        }
    }
    let total = roots.iter().map(|r| r.total_samples).sum();
    Ok(FrameTree { roots, total })
}

/// Read a `beichen-profile/1` JSON document (as written by [`write_json`])
/// back into a [`ReportInput`], de-interning every tree. This is what makes
/// the Markdown/HTML presentation regenerable from the raw JSON — e.g.
/// after a presentation-only fix — without taking a new capture. The raw
/// JSON remains the record of truth; nothing here alters it.
pub fn report_input_from_json(text: &str) -> io::Result<ReportInput> {
    let v: Value =
        serde_json::from_str(text).map_err(|e| profile_json_err(format!("invalid JSON: {e}")))?;
    if let Some(fmt) = v.get("format").and_then(Value::as_str)
        && fmt != FORMAT
    {
        return Err(profile_json_err(format!(
            "unsupported profile format {fmt:?} (expected {FORMAT:?})"
        )));
    }
    let meta: Meta = serde_json::from_value(
        v.get("meta")
            .cloned()
            .ok_or_else(|| profile_json_err("profile JSON has no meta object"))?,
    )
    .map_err(|e| profile_json_err(format!("invalid meta object: {e}")))?;
    let strings: Vec<String> = serde_json::from_value(v.get("strings").cloned().unwrap_or(Value::Null)).unwrap_or_default();
    let frame_source: Vec<u32> = serde_json::from_value(v.get("frame_source").cloned().unwrap_or(Value::Null)).unwrap_or_default();
    let sources: Vec<String> = serde_json::from_value(v.get("sources").cloned().unwrap_or(Value::Null)).unwrap_or_default();

    let mut threads = Vec::new();
    if let Some(arr) = v.get("threads").and_then(Value::as_array) {
        for t in arr {
            let tree = match t.get("tree") {
                Some(tree) => tree_from_json(tree, &strings, &frame_source, &sources)?,
                None => FrameTree::default(),
            };
            threads.push(ThreadProfile {
                name: t.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                tid: t.get("tid").and_then(Value::as_u64).unwrap_or(0),
                samples: t.get("samples").and_then(Value::as_u64).unwrap_or(0),
                tree,
            });
        }
    }

    let spikes: Vec<SpikeRec> = {
        // Spike trees are interned arrays in the JSON, which SpikeRec's own
        // Deserialize (FrameTree objects) cannot read — strip them, parse
        // the scalar fields, then de-intern each tree back by position.
        let mut spikes_value = v.get("spikes").cloned().unwrap_or(Value::Null);
        if let Some(arr) = spikes_value.as_array_mut() {
            for rec in arr.iter_mut() {
                if let Some(obj) = rec.as_object_mut() {
                    obj.remove("tree");
                }
            }
        }
        let mut raw: Vec<SpikeRec> = serde_json::from_value(spikes_value).unwrap_or_default();
        if let Some(arr) = v.get("spikes").and_then(Value::as_array) {
            for (rec, raw_rec) in raw.iter_mut().zip(arr.iter()) {
                if let Some(tree) = raw_rec.get("tree")
                    && !tree.is_null()
                {
                    rec.tree = Some(tree_from_json(tree, &strings, &frame_source, &sources)?);
                }
            }
        }
        raw
    };
    let slow_ticks: Vec<SlowTick> = spikes
        .iter()
        .map(|s| SlowTick {
            tick: s.tick,
            wall_ns: (s.wall_ms * 1e6) as u64,
            tree: s.tree.clone().unwrap_or_default(),
        })
        .collect();

    Ok(ReportInput {
        profile: Profile {
            threads,
            slow_ticks,
            dropped_samples: meta.dropped_samples,
            truncated_stacks_pct: meta.truncated_stacks_pct,
            symbols: match meta.symbols.as_str() {
                "symtab" => Symbols::Symtab,
                "none" => Symbols::None,
                _ => Symbols::Dwarf,
            },
            interval_us: meta.interval_us,
            started_ms: 0,
            duration_ms: meta.duration_ms,
        },
        meta,
        ticks: serde_json::from_value(v.get("ticks").cloned().unwrap_or(Value::Null)).unwrap_or_default(),
        phases: serde_json::from_value(v.get("phases").cloned().unwrap_or(Value::Null)).unwrap_or_default(),
        spikes,
        plugins: serde_json::from_value(v.get("plugins").cloned().unwrap_or(Value::Null)).unwrap_or_default(),
        phase_names: serde_json::from_value(v.get("phase_names").cloned().unwrap_or(Value::Null)).unwrap_or_default(),
    })
}

// ---------------------------------------------------------------------------
// Markdown writer
// ---------------------------------------------------------------------------

/// Sampled wall time in ms: the sampler is wall-clock (see module docs), so
/// this is elapsed wall time sampled on a thread, not CPU time. CPU cost
/// lives in the measured phase/plugin timers (`cpu_ms`, `guest_cpu_ms`).
fn sampled_wall_ms(samples: u64, interval_us: u32) -> f64 {
    samples as f64 * interval_us as f64 / 1000.0
}

/// Name → self samples over the given roots.
fn self_by_name(roots: &[&Node], out: &mut HashMap<String, u64>) {
    fn walk(n: &Node, out: &mut HashMap<String, u64>) {
        *out.entry(n.name.clone()).or_default() += n.self_samples;
        for c in &n.children {
            walk(c, out);
        }
    }
    for n in roots {
        walk(n, out);
    }
}

/// Name → inclusive samples, counting a recursive name once per root→leaf
/// path (the node's own total is credited to the topmost occurrence).
fn total_by_name(roots: &[&Node], out: &mut HashMap<String, u64>) {
    fn walk<'n>(n: &'n Node, ancestors: &mut Vec<&'n str>, out: &mut HashMap<String, u64>) {
        let dominated = ancestors.contains(&n.name.as_str());
        if !dominated {
            *out.entry(n.name.clone()).or_default() += n.total_samples;
            ancestors.push(&n.name);
        }
        for c in &n.children {
            walk(c, ancestors, out);
        }
        if !dominated {
            ancestors.pop();
        }
    }
    let mut ancestors = Vec::new();
    for n in roots {
        walk(n, &mut ancestors, out);
    }
}

/// Source → self samples over the given roots.
fn self_by_source(roots: &[&Node], out: &mut HashMap<String, u64>) {
    fn walk(n: &Node, out: &mut HashMap<String, u64>) {
        *out.entry(n.source.clone()).or_default() += n.self_samples;
        for c in &n.children {
            walk(c, out);
        }
    }
    for n in roots {
        walk(n, out);
    }
}

/// Is this (demangled) frame `Server::tick`? Accepts the symtab spellings
/// `<crate::server::Server>::tick` and `crate::server::Server::tick`, each
/// with an optional trailing `::h<hash>` the demangler may leave behind.
/// Plain `::tick` methods on other types (AI goals, sensors, …) do not match:
/// `Server` must be the receiver segment.
fn is_server_tick_frame(name: &str) -> bool {
    let bare = match name.rsplit_once("::") {
        Some((head, tail))
            if tail.len() > 9
                && tail.starts_with('h')
                && tail[1..].bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            head
        }
        _ => name,
    };
    match bare.strip_suffix(">::tick") {
        // `<…::Server>::tick` — the receiver segment itself must be `Server`.
        Some(recv) => recv.trim_start_matches('<').ends_with("Server"),
        None => bare.ends_with("::Server::tick"),
    }
}

/// Collect the outermost `Server::tick` nodes under `roots` (a nested match
/// below a matched node stays inside that subtree, not a second root).
fn collect_tick_roots<'a>(roots: impl Iterator<Item = &'a Node>, out: &mut Vec<&'a Node>) {
    fn walk<'a>(n: &'a Node, out: &mut Vec<&'a Node>) {
        if is_server_tick_frame(&n.name) {
            out.push(n);
            return;
        }
        for c in &n.children {
            walk(c, out);
        }
    }
    for r in roots {
        walk(r, out);
    }
}

/// The Markdown report's headline scope: the active tick work, excluding
/// parked/idle sampled wall (the tick thread sleeping between ticks and
/// every worker thread parked in a syscall).
struct ActiveScope<'a> {
    /// Subtree roots that make up the scope (usually one `Server::tick`).
    roots: Vec<&'a Node>,
    /// Sum of the roots' `total_samples` — the percentage denominator.
    total: u64,
    /// Human-readable scope description for the report header.
    label: String,
    /// Samples of the thread the scope was taken from (0 when none).
    thread_samples: u64,
}

impl<'a> ActiveScope<'a> {
    fn of(input: &'a ReportInput) -> Self {
        let mut roots: Vec<&Node> = Vec::new();
        if let Some(tt) = input.profile.tick_thread() {
            collect_tick_roots(tt.tree.roots.iter(), &mut roots);
            if !roots.is_empty() {
                let total = roots.iter().map(|r| r.total_samples).sum();
                return ActiveScope {
                    roots,
                    total,
                    label: format!(
                        "Server::tick subtree on thread `{}` (tid {})",
                        tt.name, tt.tid
                    ),
                    thread_samples: tt.samples,
                };
            }
            // Fallback: no Server::tick frame on the tick thread (stripped or
            // differently-shaped profile) — show the whole tick thread rather
            // than nothing. It still excludes the other parked threads.
            let roots: Vec<&Node> = tt.tree.roots.iter().collect();
            let total = roots.iter().map(|r| r.total_samples).sum();
            return ActiveScope {
                roots,
                total,
                label: format!(
                    "thread `{}` tree (tid {}; fallback: no Server::tick frame found)",
                    tt.name, tt.tid
                ),
                thread_samples: tt.samples,
            };
        }
        // No tick thread at all: look for Server::tick on any thread.
        collect_tick_roots(
            input.profile.threads.iter().flat_map(|t| t.tree.roots.iter()),
            &mut roots,
        );
        if !roots.is_empty() {
            let total = roots.iter().map(|r| r.total_samples).sum();
            return ActiveScope {
                roots,
                total,
                label: "Server::tick subtree (fallback: no tick thread)".into(),
                thread_samples: 0,
            };
        }
        // Last resort: every thread's tree (the pre-scope behaviour).
        let roots: Vec<&Node> = input
            .profile
            .threads
            .iter()
            .flat_map(|t| t.tree.roots.iter())
            .collect();
        let total = roots.iter().map(|r| r.total_samples).sum();
        ActiveScope {
            roots,
            total,
            label: "all threads (fallback: no tick thread, no Server::tick frame)".into(),
            thread_samples: 0,
        }
    }
}

/// The heaviest root→leaf path, leaf-first, up to `n` names.
fn hottest_path(tree: &FrameTree, n: usize) -> Vec<&str> {
    let mut path = Vec::new();
    let mut level: &[Node] = &tree.roots;
    while let Some(node) = level.iter().max_by_key(|x| x.total_samples) {
        path.push(node.name.as_str());
        level = &node.children;
    }
    path.reverse();
    path.truncate(n);
    path
}

/// The Markdown report — dense and agent-readable, at most 400 lines.
pub fn write_markdown(input: &ReportInput, w: &mut dyn Write) -> io::Result<()> {
    let m = &input.meta;
    let interval_us = if m.interval_us == 0 {
        input.profile.interval_us.max(1)
    } else {
        m.interval_us
    };
    let mut out: Vec<String> = Vec::new();
    macro_rules! l {
        ($($arg:tt)*) => { out.push(format!($($arg)*)) };
    }

    l!("# Profile {}", m.id);
    l!(
        "server={} mc={} base={} sha={}",
        m.comment.as_str().split_whitespace().next().unwrap_or(""),
        m.mc_version,
        m.base,
        m.server_sha
    );
    l!(
        "started={} duration={}ms interval={}us sampling=wall-clock threads={} only_ticks_over_ms={} symbols={} rss={}MB",
        m.started_utc,
        m.duration_ms,
        m.interval_us,
        m.threads,
        m.only_ticks_over_ms
            .map(|v| v.to_string())
            .unwrap_or_else(|| "off".into()),
        m.symbols,
        m.rss_mb
    );
    l!(
        "host={} ({} cores, {}MB) players={} entities={} chunks={} vd={} sd={}",
        m.host.cpu_model,
        m.host.cores,
        m.host.mem_total_mb,
        m.players,
        m.entities,
        m.chunks_loaded,
        m.view_distance,
        m.simulation_distance
    );
    if !m.comment.is_empty() {
        l!("comment={}", m.comment);
    }
    let plugin_names: Vec<&str> = m.plugins.iter().map(|p| p.name.as_str()).collect();
    l!("plugins=[{}]", plugin_names.join(", "));
    l!("");

    // -- Active tick work (headline scope) -----------------------------------
    // Under `--thread all` the wall-clock sampler also samples every parked
    // worker (and the tick thread asleep between ticks), so all-thread tops
    // are ~100% `syscall`. The findings and top-frame tables below are
    // therefore scoped to the active tick work; the all-thread view stays
    // in the Threads table, the raw JSON and the HTML viewer.
    let scope = ActiveScope::of(input);
    let scope_total = scope.total.max(1) as f64;
    let tick_thread = input.profile.tick_thread();
    let total_samples: u64 = input.profile.threads.iter().map(|t| t.samples).sum();
    let sample_space = total_samples.max(1) as f64;

    l!("## Active tick work");
    if scope.total > 0 {
        let share = if scope.thread_samples > 0 {
            format!(
                "{:.1}% of that thread's sampled wall, ",
                scope.total as f64 / scope.thread_samples as f64 * 100.0
            )
        } else {
            String::new()
        };
        l!(
            "scope={}: {} samples = {} sampled wall ms ({}{:.1}% of all-thread sampled wall)",
            scope.label,
            scope.total,
            fmt2(sampled_wall_ms(scope.total, interval_us)),
            share,
            scope.total as f64 / sample_space * 100.0
        );
    } else {
        l!("scope={}: no samples", scope.label);
    }
    l!(
        "note=sampled wall ms = samples x interval; wall-clock samples, not CPU (use phase cpu avg / plugin guest cpu ms for CPU). Parked/idle threads excluded here; all threads remain in the Threads table below, profile.json and the viewer."
    );
    l!("");

    // -- Findings (fixed rules) ---------------------------------------------
    let mut findings: Vec<String> = Vec::new();
    for p in &input.phases {
        if p.pct > 30.0 {
            findings.push(format!("phase `{}` = {:.1}% of tick time", p.name, p.pct));
        }
    }
    {
        let mut by_name = HashMap::new();
        self_by_name(&scope.roots, &mut by_name);
        let mut tops: Vec<(&String, &u64)> = by_name.iter().collect();
        tops.sort_by(|a, b| b.1.cmp(a.1));
        for (name, self_) in tops.into_iter().take(5) {
            let pct = *self_ as f64 / scope_total * 100.0;
            if pct > 10.0 {
                findings.push(format!(
                    "frame `{name}` = {pct:.1}% of active tick sampled wall (self)"
                ));
            }
        }
    }
    {
        let mut by_src = HashMap::new();
        self_by_source(&scope.roots, &mut by_src);
        let mut srcs: Vec<(&String, &u64)> = by_src.iter().collect();
        srcs.sort_by(|a, b| b.1.cmp(a.1));
        for (src, n) in srcs {
            if let Some(name) = src.strip_prefix("plugin:") {
                let pct = *n as f64 / scope_total * 100.0;
                if pct > 20.0 {
                    findings.push(format!(
                        "plugin `{name}` = {pct:.1}% of active tick sampled wall (self)"
                    ));
                }
            }
        }
    }
    {
        let (mut slow_wall, mut slow_wait) = (0.0, 0.0);
        for s in &input.spikes {
            slow_wall += s.wall_ms;
            slow_wait += s.blocked_ms + s.runq_ms;
        }
        if slow_wall > 0.0 && slow_wait / slow_wall > 0.20 {
            findings.push(format!(
                "{:.0}% of slow-tick time is blocked or waiting for a CPU",
                slow_wait / slow_wall * 100.0
            ));
        }
    }
    let dropped_pct =
        m.dropped_samples as f64 / (total_samples + m.dropped_samples).max(1) as f64 * 100.0;
    if dropped_pct > 5.0 {
        findings.push(format!(
            "{:.1}% of samples dropped (ring overflow)",
            dropped_pct
        ));
    }
    if m.truncated_stacks_pct > 5.0 {
        findings.push(format!(
            "{:.1}% of stacks truncated at max_frames",
            m.truncated_stacks_pct
        ));
    }

    l!("## Findings");
    if findings.is_empty() {
        l!("- none");
    }
    for f in &findings {
        l!("- {f}");
    }
    l!("");

    // -- MSPT ----------------------------------------------------------------
    let mut walls: Vec<u64> = input.ticks.iter().map(|t| t.1 * 1000).collect();
    let [min, median, p95, p99, max, mean] = mspt_stats(&mut walls);
    l!("## MSPT (tick wall)");
    l!(
        "min={} median={} p95={} p99={} max={} mean={} | tps s1={} s5={} m1={}",
        fmt2(min),
        fmt2(median),
        fmt2(p95),
        fmt2(p99),
        fmt2(max),
        fmt2(mean),
        fmt2(tps_window(&input.ticks, 20)),
        fmt2(tps_window(&input.ticks, 100)),
        fmt2(tps_window(&input.ticks, 1200))
    );
    l!("");

    // -- Phases ---------------------------------------------------------------
    l!("## Phases (wall avg | wall max | cpu avg | blocked avg | % of tick)");
    l!("| phase | wall avg ms | wall max ms | cpu avg ms | blocked avg ms | % |");
    l!("|---|---|---|---|---|---|");
    for p in input.phases.iter().take(20) {
        l!(
            "| {} | {} | {} | {} | {} | {:.1} |",
            p.name,
            fmt2(p.wall_ms_avg),
            fmt2(p.wall_ms_max),
            fmt2(p.cpu_ms_avg),
            fmt2(p.blocked_ms_avg),
            p.pct
        );
    }
    l!("");

    // -- Top frames (active tick work) -----------------------------------------
    // Percentages are of the active scope above. All-thread tops are not
    // printed: under `--thread all` they are dominated by parked workers.
    // Every thread's stacks remain in profile.json / the viewer.
    {
        let mut self_tot: HashMap<String, u64> = HashMap::new();
        let mut incl_tot: HashMap<String, u64> = HashMap::new();
        self_by_name(&scope.roots, &mut self_tot);
        total_by_name(&scope.roots, &mut incl_tot);
        l!("## Top 40 frames by self time (active tick work)");
        l!("| frame | self % of active | sampled wall ms | samples |");
        l!("|---|---|---|---|");
        let mut rows: Vec<(&String, &u64)> = self_tot.iter().collect();
        rows.sort_by(|a, b| b.1.cmp(a.1));
        for (name, n) in rows.into_iter().take(40) {
            l!(
                "| `{}` | {:.1}% | {} | {} |",
                name,
                *n as f64 / scope_total * 100.0,
                fmt2(sampled_wall_ms(*n, interval_us)),
                n
            );
        }
        l!("");
        l!("## Top 40 frames by total time (active tick work)");
        l!("| frame | total % of active | sampled wall ms | samples |");
        l!("|---|---|---|---|");
        let mut rows: Vec<(&String, &u64)> = incl_tot.iter().collect();
        rows.sort_by(|a, b| b.1.cmp(a.1));
        for (name, n) in rows.into_iter().take(40) {
            l!(
                "| `{}` | {:.1}% | {} | {} |",
                name,
                *n as f64 / scope_total * 100.0,
                fmt2(sampled_wall_ms(*n, interval_us)),
                n
            );
        }
        l!("");
    }

    // -- Call tree (active tick work) -------------------------------------------
    l!("## Active tick work call tree (>= 1% of active; % = of active sampled wall)");
    if !scope.roots.is_empty() {
        let denom = scope_total;
        let mut lines = 0usize;
        const TREE_MAX_LINES: usize = 90;
        fn emit(
            out: &mut Vec<String>,
            node: &Node,
            depth: usize,
            denom: f64,
            interval_us: u32,
            lines: &mut usize,
        ) {
            const MAX_LINES: usize = 90;
            if *lines >= MAX_LINES || depth > 32 {
                return;
            }
            out.push(format!(
                "{}{:.1}% {} sampled-wall-ms {}",
                "  ".repeat(depth),
                node.total_samples as f64 / denom * 100.0,
                fmt2(sampled_wall_ms(node.total_samples, interval_us)),
                node.name
            ));
            *lines += 1;
            for c in &node.children {
                if c.total_samples as f64 / denom >= 0.01 {
                    emit(out, c, depth + 1, denom, interval_us, lines);
                }
            }
        }
        for r in &scope.roots {
            if r.total_samples as f64 / denom >= 0.01 {
                emit(&mut out, r, 0, denom, interval_us, &mut lines);
            }
        }
        if lines >= TREE_MAX_LINES {
            l!("… (tree truncated; full tree in profile.json)");
        }
    } else {
        l!("(no samples)");
    }
    l!("");

    // -- Plugins ---------------------------------------------------------------
    // Sorted by guest CPU (measured timer, not sampled) descending so the
    // largest plugins are always visible — the old code took the first 8 in
    // input order, which dropped the heaviest plugin entirely on long lists.
    // Every plugin gets a row; entry/import detail rows share a budget so
    // the section cannot push the report over its line cap.
    if !input.plugins.is_empty() {
        l!("## Plugins (measured timers, sorted by guest cpu ms desc)");
        l!("| plugin | calls | guest cpu ms | guest wall ms | host ms |");
        l!("|---|---|---|---|---|");
        let mut plugins: Vec<&PluginRec> = input.plugins.iter().collect();
        plugins.sort_by(|a, b| {
            b.guest_cpu_ms
                .partial_cmp(&a.guest_cpu_ms)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    b.guest_wall_ms
                        .partial_cmp(&a.guest_wall_ms)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.name.cmp(&b.name))
        });
        const PLUGIN_DETAIL_BUDGET: usize = 48;
        let mut detail_left = PLUGIN_DETAIL_BUDGET;
        let mut detail_skipped = false;
        for p in plugins {
            l!(
                "| {} | {} | {} | {} | {} |",
                p.name,
                p.calls,
                fmt2(p.guest_cpu_ms),
                fmt2(p.guest_wall_ms),
                fmt2(p.host_ms)
            );
            let mut entries: Vec<&EntryRec> = p.by_entry.iter().collect();
            entries.sort_by(|a, b| {
                b.guest_ms
                    .partial_cmp(&a.guest_ms)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            for e in entries.iter().take(3) {
                if detail_left == 0 {
                    detail_skipped = true;
                    break;
                }
                detail_left -= 1;
                l!(
                    "|  ↳ entry `{}` | {} | {} | | |",
                    e.entry,
                    e.calls,
                    fmt2(e.guest_ms)
                );
            }
            let mut imports: Vec<&ImportRec> = p.by_import.iter().collect();
            imports.sort_by(|a, b| b.ms.partial_cmp(&a.ms).unwrap_or(std::cmp::Ordering::Equal));
            for e in imports.iter().take(3) {
                if detail_left == 0 {
                    detail_skipped = true;
                    break;
                }
                detail_left -= 1;
                l!(
                    "|  ↳ import `{}` | {} | {} | | |",
                    e.import,
                    e.calls,
                    fmt2(e.ms)
                );
            }
        }
        if detail_skipped {
            l!("… (entry/import detail capped; full by_entry/by_import in profile.json)");
        }
        l!("");
    }

    // -- Slowest ticks ---------------------------------------------------------
    if !input.spikes.is_empty() {
        l!("## Slowest ticks");
        l!("| tick | wall ms | cpu ms | runq ms | blocked ms | dominant | top stack |");
        l!("|---|---|---|---|---|---|---|");
        for s in input.spikes.iter().take(SPIKES_CAP) {
            let stack = s
                .tree
                .as_ref()
                .map(|t| hottest_path(t, 3).join(" < "))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "—".into());
            l!(
                "| {} | {} | {} | {} | {} | {} | {} |",
                s.tick,
                fmt2(s.wall_ms),
                fmt2(s.cpu_ms),
                fmt2(s.runq_ms),
                fmt2(s.blocked_ms),
                s.dominant_phase,
                stack
            );
        }
        l!("");
    }

    // -- Per-thread counts -----------------------------------------------------
    // All-thread access is retained here (and in the raw JSON / viewer): the
    // tick thread is pinned first so it cannot fall off a samples-sorted
    // top-N when dozens of equally-parked workers tie it, then the rest by
    // sampled wall. Every parked thread accumulates ~duration/interval
    // samples, so near-equal counts mean "parked", not "busy".
    l!("## Threads (sampled wall; parked threads tie at ~duration/interval samples)");
    l!("| thread | tid | samples | % of all sampled wall |");
    l!("|---|---|---|---|");
    let mut threads: Vec<&ThreadProfile> = input.profile.threads.iter().collect();
    threads.sort_by(|a, b| b.samples.cmp(&a.samples));
    if let Some(tt) = tick_thread {
        if let Some(pos) = threads.iter().position(|t| std::ptr::eq(*t, tt)) {
            let tt = threads.remove(pos);
            threads.insert(0, tt);
        }
    }
    let shown = threads.len().min(32);
    for t in threads.iter().take(shown) {
        l!(
            "| {} | {} | {} | {:.1} |",
            t.name,
            t.tid,
            t.samples,
            t.samples as f64 / sample_space * 100.0
        );
    }
    if threads.len() > shown {
        l!(
            "… ({} more threads in profile.json)",
            threads.len() - shown
        );
    }

    // -- 400-line cap ------------------------------------------------------------
    if out.len() > MARKDOWN_CAP {
        out.truncate(MARKDOWN_CAP - 1);
        out.push("… (truncated at 400 lines)".into());
    }
    for line in out {
        w.write_all(line.as_bytes())?;
        w.write_all(b"\n")?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// HTML writer
// ---------------------------------------------------------------------------

/// The single-file spark-style viewer. When it is served over HTTP it fetches
/// `data.json` beside itself every 5 s; the file writers embed the JSON in
/// place of [`DATA_MARKER`] instead.
pub const VIEWER_HTML: &str = include_str!("../assets/viewer.html");

/// Marker in `viewer.html` that the data block replaces.
const DATA_MARKER: &str = "<!--BEICHEN_PROFILE_DATA-->";

/// Serialize `input` and embed it in the viewer. The JSON goes into a
/// `<script type="application/json" id="profile-data">` block replacing the
/// `<!--BEICHEN_PROFILE_DATA-->` marker; `</` inside the JSON is escaped as
/// `<\/` so the data cannot close the script element.
pub fn write_html(input: &ReportInput, w: &mut dyn Write) -> io::Result<()> {
    let mut json = Vec::new();
    write_json(input, &mut json)?;
    let mut json = String::from_utf8(json).map_err(io::Error::other)?;
    json = json.replace("</", "<\\/");

    let block =
        format!("<script type=\"application/json\" id=\"profile-data\">\n{json}\n</script>");
    let page = if let Some(pos) = VIEWER_HTML.find(DATA_MARKER) {
        format!(
            "{}{}{}",
            &VIEWER_HTML[..pos],
            block,
            &VIEWER_HTML[pos + DATA_MARKER.len()..]
        )
    } else if let Some(pos) = VIEWER_HTML.rfind("</body>") {
        format!("{}{}\n{}", &VIEWER_HTML[..pos], block, &VIEWER_HTML[pos..])
    } else {
        format!("{VIEWER_HTML}\n{block}")
    };
    w.write_all(page.as_bytes())
}
