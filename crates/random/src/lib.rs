//! Vanilla 26.1.2 RNG ports.
//!
//! - `RandomSource` / `BitRandomSource` — `RandomSource`,
//!   `BitRandomSource`
//! - `LegacyRandomSource` — `LegacyRandomSource`
//! - `SingleThreadedRandomSource` — `SingleThreadedRandomSource`
//! - `Xoroshiro128PlusPlus` / `XoroshiroRandomSource` — the xoroshiro files
//! - `RandomSupport` — `RandomSupport` (mixStafford13, 128-bit seeds, MD5)
//! - `PositionalRandomFactory` — `PositionalRandomFactory`
//! - `WorldgenRandom` — `WorldgenRandom`
//! - `MarsagliaPolarGaussian` — `MarsagliaPolarGaussian`
//! - `GameRng` (`game`) — the seedable *gameplay* stream (not a vanilla
//!   port; the one place every non-port-exact random draw comes from).

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::panic::Location;
use std::sync::OnceLock;

pub mod game;

pub use game::GameRng;

/// Per-stream draw tracing for `parity-probe` (feature `draw-trace`).
///
/// Every public draw of every random source in this crate (`Legacy`,
/// `SingleThreaded`, `Xoroshiro`, `GameRng`, `WorldgenRandom`) is one
/// record keyed by `(case, tick, dim, sub, subj, stream)` with a
/// per-stream `idx` monotonic from 0:
///
/// ```text
/// draw case=0 tick=12 dim=minecraft:overworld sub=random subj=pos:0,0,0 stream=level idx=3 kind=intb val=4:2 at=src/main.rs:123
/// ```
///
/// `dim`/`sub`/`subj`/`stream` are probe-set context ([`set_tick`],
/// [`enter`], …); an empty context `stream` falls back to the source
/// kind. With `$BEICHEN_RNG_TRACE` set the record is written v2
/// (default) or legacy v1 (`<kind> <value> <file>:<line>`, the pre-v2
/// format) when `$BEICHEN_RNG_TRACE_V1` is set, and `case N` marks
/// each harness case and resets the per-stream counters. Without the
/// variable (and without the feature) nothing is written and the
/// draw sites compile away — no production overhead; when the
/// feature is unified in but the variable is unset, every draw site
/// and scoped helper short-circuits on one flag read ([`trace_active`])
/// before any allocation, formatting or counter access. The Java
/// oracle's `PARITY_RNG_TRACE` writes the same v2/v1 shapes (see
/// `dev.beichen.parity.DrawTrace`), and
/// [`first_divergence`] / `tools/parity/draw_trace_harness.py`
/// verify two traces per-stream, ignoring `at` and the global
/// interleaving of independent streams.
pub mod draw_trace {
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::fmt::Display;
    #[cfg(feature = "draw-trace")]
    use std::panic::Location;

    #[cfg(feature = "draw-trace")]
    static SINK: std::sync::LazyLock<Option<std::sync::Mutex<std::fs::File>>> =
        std::sync::LazyLock::new(|| {
            std::env::var_os("BEICHEN_RNG_TRACE").map(|path| {
                std::sync::Mutex::new(
                    std::fs::File::create(path).expect("BEICHEN_RNG_TRACE is not writable"),
                )
            })
        });

    #[cfg(feature = "draw-trace")]
    static SINK_V1: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("BEICHEN_RNG_TRACE_V1").is_some());

    /// Probe-set context attached to every record on this thread.
    /// `tick = -1` and empty fields mean "unset"; an empty `stream`
    /// means "use the source kind".
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct DrawContext {
        pub tick: i64,
        pub dim: String,
        pub sub: String,
        pub subj: String,
        pub stream: String,
    }

    impl DrawContext {
        /// Unset context: `tick = -1`, dimension/subsystem/subject
        /// `-`, stream empty (source kind).
        pub fn new() -> Self {
            Self {
                tick: -1,
                dim: "-".into(),
                sub: "-".into(),
                subj: "-".into(),
                stream: String::new(),
            }
        }
    }

    /// One recorded draw.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct DrawRecord {
        pub case: i64,
        pub tick: i64,
        pub dim: String,
        pub sub: String,
        pub subj: String,
        pub stream: String,
        pub idx: u64,
        pub kind: String,
        pub val: String,
        pub at: String,
    }

    /// Replace whitespace and `|`/`=` (field separators) with `_`;
    /// empty becomes `-`. Applied to every field of a v2 line.
    pub fn sanitize(value: &str) -> String {
        if value.is_empty() {
            return "-".into();
        }
        value
            .chars()
            .map(|c| if c.is_whitespace() || c == '|' || c == '=' { '_' } else { c })
            .collect()
    }

    impl DrawRecord {
        /// Per-stream identity: `(case, dim, sub, subj, stream)`.
        pub fn key(&self) -> String {
            format!(
                "{}|{}|{}|{}|{}",
                self.case, self.dim, self.sub, self.subj, self.stream
            )
        }

        /// The v2 line for this record.
        pub fn to_line(&self) -> String {
            format!(
                "draw case={} tick={} dim={} sub={} subj={} stream={} idx={} kind={} val={} at={}",
                self.case,
                self.tick,
                sanitize(&self.dim),
                sanitize(&self.sub),
                sanitize(&self.subj),
                sanitize(&self.stream),
                self.idx,
                sanitize(&self.kind),
                sanitize(&self.val),
                sanitize(&self.at),
            )
        }

        /// Parse one v2 (`draw …`) or v1 (`<kind> <value> <at…>`) line.
        /// `case N` marker lines parse to `None` (see [`parse_lines`]).
        /// A v1 record gets `case/tick = -1`, `dim/sub/subj = -`,
        /// `stream = legacy`, `idx = 0`; [`parse_lines`] reassigns
        /// `case` and the sequential per-stream `idx`.
        pub fn parse_line(line: &str) -> Option<Self> {
            let line = line.trim();
            if line.is_empty() || line.starts_with("case ") {
                return None;
            }
            if let Some(rest) = line.strip_prefix("draw ") {
                let mut rec = Self {
                    case: -1,
                    tick: -1,
                    dim: "-".into(),
                    sub: "-".into(),
                    subj: "-".into(),
                    stream: "legacy".into(),
                    idx: 0,
                    kind: String::new(),
                    val: String::new(),
                    at: "-".into(),
                };
                for token in rest.split_whitespace() {
                    let Some((field, value)) = token.split_once('=') else {
                        continue;
                    };
                    match field {
                        "case" => rec.case = value.parse().unwrap_or(-1),
                        "tick" => rec.tick = value.parse().unwrap_or(-1),
                        "dim" => rec.dim = value.into(),
                        "sub" => rec.sub = value.into(),
                        "subj" => rec.subj = value.into(),
                        "stream" => rec.stream = value.into(),
                        "idx" => rec.idx = value.parse().unwrap_or(0),
                        "kind" => rec.kind = value.into(),
                        "val" => rec.val = value.into(),
                        "at" => rec.at = value.into(),
                        _ => {}
                    }
                }
                if rec.kind.is_empty() {
                    return None;
                }
                return Some(rec);
            }
            // Legacy v1: `<kind> <value> <at…>` (Java `at` may hold
            // several space-separated frames; keep them joined).
            let mut parts = line.splitn(3, ' ');
            let kind = parts.next()?;
            let val = parts.next()?;
            let at = parts.next().unwrap_or("-").replace(' ', ",");
            Some(Self {
                case: -1,
                tick: -1,
                dim: "-".into(),
                sub: "-".into(),
                subj: "-".into(),
                stream: "legacy".into(),
                idx: 0,
                kind: kind.into(),
                val: val.into(),
                at,
            })
        }
    }

    /// Parse a whole trace: `case N` markers set the case of the
    /// records that follow (v1 records only), and v1 records receive
    /// their sequential per-stream `idx` in file order. Non-draw
    /// lines are skipped.
    pub fn parse_lines(text: &str) -> Vec<DrawRecord> {
        let mut case = -1i64;
        let mut sequential: HashMap<String, u64> = HashMap::new();
        let mut out = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if let Some(n) = line.strip_prefix("case ") {
                case = n.trim().parse().unwrap_or(-1);
                continue;
            }
            let Some(mut rec) = DrawRecord::parse_line(line) else {
                continue;
            };
            if !line.starts_with("draw ") {
                rec.case = case;
                let next = sequential.entry(rec.key()).or_insert(0);
                rec.idx = *next;
                *next += 1;
            }
            out.push(rec);
        }
        out
    }

    /// The first place two traces disagree, pinpointed to one
    /// per-stream record. Compared fields: everything but `at`.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Divergence {
        /// Per-stream key of the diverging record ([`DrawRecord::key`]).
        pub key: String,
        /// Draw index within that stream.
        pub idx: u64,
        /// Tick of the diverging record (the earlier side's tick).
        pub tick: i64,
        /// `value` | `kind` | `tick` | `idx` | `missing-in-probe` |
        /// `missing-in-oracle` | `duplicate-idx-oracle` |
        /// `duplicate-idx-probe`.
        pub reason: &'static str,
        pub oracle: Option<DrawRecord>,
        pub probe: Option<DrawRecord>,
    }

    impl Divergence {
        /// One-line pinpoint for harness reports.
        pub fn describe(&self) -> String {
            format!(
                "first divergence: stream={} idx={} tick={} reason={} oracle={:?} probe={:?}",
                self.key,
                self.idx,
                self.tick,
                self.reason,
                self.oracle.as_ref().map(|r| format!("{}={}", r.kind, r.val)),
                self.probe.as_ref().map(|r| format!("{}={}", r.kind, r.val)),
            )
        }
    }

    impl Display for Divergence {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(&self.describe())
        }
    }

    /// First divergence between an oracle trace and a probe trace,
    /// compared **per stream**: records are grouped by
    /// [`DrawRecord::key`], ordered by `idx` within the group, and
    /// compared position by position (kind, value, tick, idx).
    /// Global interleaving is ignored, so reordering independent
    /// streams is not a divergence. Among diverging streams the
    /// earliest `(tick, idx, key)` wins. `None` means the traces
    /// agree on every stream.
    pub fn first_divergence(
        oracle: &[DrawRecord],
        probe: &[DrawRecord],
    ) -> Option<Divergence> {
        fn group(records: &[DrawRecord]) -> BTreeMap<String, Vec<DrawRecord>> {
            let mut groups: BTreeMap<String, Vec<DrawRecord>> = BTreeMap::new();
            for record in records {
                groups.entry(record.key()).or_default().push(record.clone());
            }
            for records in groups.values_mut() {
                records.sort_by_key(|r| r.idx);
            }
            groups
        }

        fn duplicate(records: &[DrawRecord]) -> Option<&DrawRecord> {
            records
                .windows(2)
                .find(|pair| pair[0].idx == pair[1].idx)
                .map(|pair| &pair[1])
        }

        let oracle_groups = group(oracle);
        let probe_groups = group(probe);
        let keys: BTreeSet<&String> = oracle_groups.keys().chain(probe_groups.keys()).collect();
        let mut candidates: Vec<Divergence> = Vec::new();
        for key in keys {
            let empty: &[DrawRecord] = &[];
            let oracle_stream = oracle_groups.get(key).map(Vec::as_slice).unwrap_or(empty);
            let probe_stream = probe_groups.get(key).map(Vec::as_slice).unwrap_or(empty);
            let candidate = if let Some(record) = duplicate(oracle_stream) {
                Some(Divergence {
                    key: key.clone(),
                    idx: record.idx,
                    tick: record.tick,
                    reason: "duplicate-idx-oracle",
                    oracle: Some(record.clone()),
                    probe: probe_stream.iter().find(|r| r.idx == record.idx).cloned(),
                })
            } else if let Some(record) = duplicate(probe_stream) {
                Some(Divergence {
                    key: key.clone(),
                    idx: record.idx,
                    tick: record.tick,
                    reason: "duplicate-idx-probe",
                    oracle: oracle_stream.iter().find(|r| r.idx == record.idx).cloned(),
                    probe: Some(record.clone()),
                })
            } else {
                let mut found = None;
                for position in 0..oracle_stream.len().max(probe_stream.len()) {
                    match (oracle_stream.get(position), probe_stream.get(position)) {
                        (Some(a), Some(b)) => {
                            let reason = if a.kind != b.kind {
                                Some("kind")
                            } else if a.val != b.val {
                                Some("value")
                            } else if a.tick != b.tick {
                                Some("tick")
                            } else if a.idx != b.idx {
                                Some("idx")
                            } else {
                                None
                            };
                            if let Some(reason) = reason {
                                found = Some(Divergence {
                                    key: key.clone(),
                                    idx: a.idx.min(b.idx),
                                    tick: a.tick.min(b.tick),
                                    reason,
                                    oracle: Some(a.clone()),
                                    probe: Some(b.clone()),
                                });
                                break;
                            }
                        }
                        (Some(a), None) => {
                            found = Some(Divergence {
                                key: key.clone(),
                                idx: a.idx,
                                tick: a.tick,
                                reason: "missing-in-probe",
                                oracle: Some(a.clone()),
                                probe: None,
                            });
                            break;
                        }
                        (None, Some(b)) => {
                            found = Some(Divergence {
                                key: key.clone(),
                                idx: b.idx,
                                tick: b.tick,
                                reason: "missing-in-oracle",
                                oracle: None,
                                probe: Some(b.clone()),
                            });
                            break;
                        }
                        (None, None) => break,
                    }
                }
                found
            };
            if let Some(divergence) = candidate {
                candidates.push(divergence);
            }
        }
        candidates.into_iter().min_by(|a, b| {
            (a.tick, a.idx, &a.key).cmp(&(b.tick, b.idx, &b.key))
        })
    }

    /// Verify two trace texts per-stream; `Ok(n)` is the number of
    /// matched oracle records, `Err` pinpoints the first divergence.
    pub fn verify_lines(oracle: &str, probe: &str) -> Result<usize, Divergence> {
        let oracle_records = parse_lines(oracle);
        let probe_records = parse_lines(probe);
        match first_divergence(&oracle_records, &probe_records) {
            Some(divergence) => Err(divergence),
            None => Ok(oracle_records.len()),
        }
    }

    thread_local! {
        static CONTEXT: RefCell<DrawContext> = RefCell::new(DrawContext::new());
        static CASE: Cell<i64> = const { Cell::new(-1) };
        static COUNTERS: RefCell<HashMap<String, u64>> = RefCell::new(HashMap::new());
        static STREAM_OVERRIDE: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        static SUPPRESS: Cell<u32> = const { Cell::new(0) };
        static MEMORY: RefCell<Vec<DrawRecord>> = const { RefCell::new(Vec::new()) };
        static CAPTURE: Cell<bool> = const { Cell::new(false) };
    }

    /// Whether this thread can emit records: a capture is open, or the
    /// `BEICHEN_RNG_TRACE` sink resolved (feature builds only; without
    /// the feature every draw site compiles away). When false every
    /// public API — `enter`, `with_stream_override`, `suppress`,
    /// `draw_for`, `case`, … — returns early, so a draw costs one
    /// `Cell<bool>` read and nothing else: no allocations, no
    /// formatting, no `HashMap` access.
    pub fn trace_active() -> bool {
        if CAPTURE.with(Cell::get) {
            return true;
        }
        #[cfg(feature = "draw-trace")]
        {
            SINK.is_some()
        }
        #[cfg(not(feature = "draw-trace"))]
        {
            false
        }
    }

    /// The current thread's draw context.
    pub fn context() -> DrawContext {
        CONTEXT.with(|ctx| ctx.borrow().clone())
    }

    /// Replace the whole draw context.
    pub fn set_context(ctx: DrawContext) {
        CONTEXT.with(|current| *current.borrow_mut() = ctx);
    }

    /// Back to the unset context (case and counters kept).
    pub fn clear_context() {
        set_context(DrawContext::new());
    }

    /// Set only the tick of the current context.
    pub fn set_tick(tick: i64) {
        if !trace_active() {
            return;
        }
        CONTEXT.with(|ctx| ctx.borrow_mut().tick = tick);
    }

    /// Set only the dimension field `dim` of the current context.
    pub fn set_dimension(dim: impl Into<String>) {
        if !trace_active() {
            return;
        }
        CONTEXT.with(|ctx| ctx.borrow_mut().dim = dim.into());
    }

    /// Set only the subsystem field `sub` of the current context.
    pub fn set_subsystem(sub: impl Into<String>) {
        if !trace_active() {
            return;
        }
        CONTEXT.with(|ctx| ctx.borrow_mut().sub = sub.into());
    }

    /// Set only the subject field `subj` (entity id, chunk, pos, …)
    /// of the current context.
    pub fn set_subject(subj: impl Into<String>) {
        if !trace_active() {
            return;
        }
        CONTEXT.with(|ctx| ctx.borrow_mut().subj = subj.into());
    }

    /// Set only the explicit stream name (empty = source kind).
    pub fn set_stream(stream: impl Into<String>) {
        if !trace_active() {
            return;
        }
        CONTEXT.with(|ctx| ctx.borrow_mut().stream = stream.into());
    }

    /// The current case index (`-1` before any [`case`] call).
    pub fn current_case() -> i64 {
        CASE.with(Cell::get)
    }

    /// Restart every per-stream draw index at 0.
    pub fn reset_stream_counters() {
        COUNTERS.with(|counters| counters.borrow_mut().clear());
    }

    /// Drop all tracing state on this thread (context, case,
    /// counters, overrides, suppression, captured records).
    pub fn reset_all() {
        clear_context();
        CASE.with(|case| case.set(-1));
        reset_stream_counters();
        STREAM_OVERRIDE.with(|stack| stack.borrow_mut().clear());
        SUPPRESS.with(|depth| depth.set(0));
        MEMORY.with(|memory| memory.borrow_mut().clear());
        CAPTURE.with(|on| on.set(false));
    }

    /// Scoped context: restores the previous context on drop.
    /// `previous` is `None` when the enter ran with no trace active.
    pub struct ContextGuard {
        previous: Option<DrawContext>,
    }

    impl Drop for ContextGuard {
        fn drop(&mut self) {
            if let Some(previous) = self.previous.take() {
                set_context(previous);
            }
        }
    }

    /// Enter `(tick, dim, sub, subj, stream)` until the returned
    /// guard drops. An empty `stream` means "use the source kind".
    /// With no sink and no capture this allocates nothing: the stored
    /// `Option<DrawContext>` is `None`, the arguments are never
    /// `into()`'d, and the guard's drop is free.
    pub fn enter(
        tick: i64,
        dim: impl Into<String>,
        sub: impl Into<String>,
        subj: impl Into<String>,
        stream: impl Into<String>,
    ) -> ContextGuard {
        let previous = if trace_active() {
            let previous = context();
            set_context(DrawContext {
                tick,
                dim: dim.into(),
                sub: sub.into(),
                subj: subj.into(),
                stream: stream.into(),
            });
            Some(previous)
        } else {
            let _ = (tick, dim, sub, subj, stream);
            None
        };
        ContextGuard { previous }
    }

    /// Scoped source-kind override (used by the `SingleThreaded`
    /// wrapper so its draws name `single-threaded`, not `legacy`).
    /// An explicit context stream still wins over the override.
    /// `Some(true)` means a value is on the stack; `None`/`Some(false)`
    /// means the push was skipped (no trace active) and the drop is
    /// free.
    pub struct StreamOverrideGuard(Option<bool>);

    impl Drop for StreamOverrideGuard {
        fn drop(&mut self) {
            if self.0.take() == Some(true) {
                STREAM_OVERRIDE.with(|stack| {
                    stack.borrow_mut().pop();
                });
            }
        }
    }

    /// Push a source-kind override until the returned guard drops.
    /// With no trace active this pushes nothing, so callers in hot
    /// paths (every `SingleThreaded` draw) pay only the activity check.
    pub fn with_stream_override(source_kind: impl Into<String>) -> StreamOverrideGuard {
        if trace_active() {
            STREAM_OVERRIDE.with(|stack| stack.borrow_mut().push(source_kind.into()));
            StreamOverrideGuard(Some(true))
        } else {
            let _ = source_kind;
            StreamOverrideGuard(None)
        }
    }

    /// Scoped suppression: draws taken under the guard produce no
    /// record and advance no counter (used where the other side of
    /// a trace cannot observe the inner draws: `fork`, the inner
    /// draws of `nextGaussian`, `WorldgenRandom.next`).
    /// `Some(true)` means the depth was bumped; `None`/`Some(false)`
    /// means the bump was skipped (no trace active) and the drop is
    /// free.
    pub struct SuppressGuard(Option<bool>);

    impl Drop for SuppressGuard {
        fn drop(&mut self) {
            if self.0.take() == Some(true) {
                SUPPRESS.with(|depth| depth.set(depth.get().saturating_sub(1)));
            }
        }
    }

    /// Suppress recording until the returned guard drops.
    /// With no trace active nothing can record anyway, so the TLS
    /// counter is left alone: the guard costs one `Cell<bool>` read.
    pub fn suppress() -> SuppressGuard {
        if trace_active() {
            SUPPRESS.with(|depth| depth.set(depth.get() + 1));
            SuppressGuard(Some(true))
        } else {
            SuppressGuard(None)
        }
    }

    /// Whether recording is currently suppressed on this thread.
    pub fn is_suppressed() -> bool {
        SUPPRESS.with(|depth| depth.get() > 0)
    }

    /// Start capturing records in memory (see [`captured`],
    /// [`capture_stop`]); also resets counters and the case. For
    /// tests and replay checks that must not touch a file.
    pub fn capture_start() {
        reset_all();
        CAPTURE.with(|on| on.set(true));
    }

    /// Records captured since [`capture_start`].
    pub fn captured() -> Vec<DrawRecord> {
        MEMORY.with(|memory| memory.borrow().clone())
    }

    /// Stop capturing and drain the captured records.
    pub fn capture_stop() -> Vec<DrawRecord> {
        CAPTURE.with(|on| on.set(false));
        MEMORY.with(|memory| std::mem::take(&mut *memory.borrow_mut()))
    }

    /// Build the next record for `(kind, value)` under the current
    /// context, advancing that stream's `idx`. `None` while
    /// suppressed (no counter advances) and `None` with no trace
    /// active, so a caller may also run outside `draw-trace` builds.
    /// Successful sources call this only under
    /// `#[cfg(feature = "draw-trace")]` (via [`draw_for`]), so
    /// production builds pay nothing.
    pub fn record_for(
        source_kind: &str,
        kind: impl Display,
        value: impl Display,
        at: &str,
    ) -> Option<DrawRecord> {
        if !trace_active() || is_suppressed() {
            return None;
        }
        let ctx = context();
        let stream = if !ctx.stream.is_empty() {
            ctx.stream.clone()
        } else if let Some(kind_override) = STREAM_OVERRIDE.with(|s| s.borrow().last().cloned()) {
            kind_override
        } else {
            source_kind.to_string()
        };
        let mut record = DrawRecord {
            case: current_case(),
            tick: ctx.tick,
            dim: if ctx.dim.is_empty() { "-".into() } else { ctx.dim },
            sub: if ctx.sub.is_empty() { "-".into() } else { ctx.sub },
            subj: if ctx.subj.is_empty() { "-".into() } else { ctx.subj },
            stream,
            idx: 0,
            kind: kind.to_string(),
            val: value.to_string(),
            at: at.to_string(),
        };
        COUNTERS.with_borrow_mut(|counters| {
            let next = counters.entry(record.key()).or_insert(0);
            record.idx = *next;
            *next += 1;
        });
        Some(record)
    }

    #[cfg(feature = "draw-trace")]
    fn emit(record: &DrawRecord) {
        if CAPTURE.with(Cell::get) {
            MEMORY.with(|memory| memory.borrow_mut().push(record.clone()));
        }
        if let Some(file) = SINK.as_ref() {
            use std::io::Write;
            let mut file = file.lock().unwrap_or_else(|e| e.into_inner());
            if *SINK_V1 {
                let _ = writeln!(file, "{} {} {}", record.kind, record.val, record.at);
            } else {
                let _ = writeln!(file, "{}", record.to_line());
            }
        }
    }

    /// Record one draw of `source_kind` attributed to the caller.
    /// The Java wrapper passes the wrapped source's kind the same
    /// way, so both sides name streams identically.
    /// With the feature compiled in but no `$BEICHEN_RNG_TRACE` (and
    /// no open capture) this is one `Cell<bool>` read: the
    /// `file:line` `format!`, the value's `Display` and the record
    /// allocation all run only when a line can actually be written.
    #[track_caller]
    pub fn draw_for(source_kind: &str, kind: impl Display, value: impl Display) {
        #[cfg(feature = "draw-trace")]
        {
            if !trace_active() {
                return;
            }
            let at = Location::caller();
            let site = format!("{}:{}", at.file(), at.line());
            if let Some(record) = record_for(source_kind, kind, value, &site) {
                emit(&record);
            }
        }
        #[cfg(not(feature = "draw-trace"))]
        let _ = (source_kind, kind, value);
    }

    /// One draw of a `LegacyRandomSource`, attributed to its caller
    /// (the historical entry point; v2 lines carry the context).
    #[track_caller]
    pub fn draw(kind: &str, value: impl Display) {
        draw_for("legacy", kind, value);
    }

    /// The `case N` marker, numbered as the harness numbers its
    /// cases. Sets the current case and resets the per-stream
    /// counters, so `idx` restarts at 0 for every stream of the case.
    /// With no trace active the counters stay dirty in memory (they
    /// reset on the next [`capture_start`] or marker anyway) and this
    /// is one `Cell` write plus the activity check.
    pub fn case(index: usize) {
        CASE.with(|case| case.set(index as i64));
        #[cfg(feature = "draw-trace")]
        if trace_active() {
            reset_stream_counters();
            if let Some(file) = SINK.as_ref() {
                use std::io::Write;
                let mut file = file.lock().unwrap_or_else(|e| e.into_inner());
                let _ = writeln!(file, "case {index}");
            }
        }
        #[cfg(not(feature = "draw-trace"))]
        {
            if CAPTURE.with(Cell::get) {
                reset_stream_counters();
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn rec(case: i64, tick: i64, stream: &str, idx: u64, kind: &str, val: &str) -> DrawRecord {
            DrawRecord {
                case,
                tick,
                dim: "-".into(),
                sub: "-".into(),
                subj: "-".into(),
                stream: stream.into(),
                idx,
                kind: kind.into(),
                val: val.into(),
                at: "x.rs:1".into(),
            }
        }

        #[test]
        fn v2_roundtrip_and_sanitize() {
            let mut original = rec(2, 7, "lev el", 3, "intb", "4:2");
            original.dim = "minecraft:over world".into();
            original.at = "a b.rs:9".into();
            original.subj = "pos:0, 0,0".into();
            let parsed = DrawRecord::parse_line(&original.to_line()).expect("v2 line");
            assert_eq!(parsed.case, 2);
            assert_eq!(parsed.tick, 7);
            assert_eq!(parsed.idx, 3);
            assert_eq!(parsed.kind, "intb");
            assert_eq!(parsed.val, "4:2");
            let reparsed = DrawRecord::parse_line(&parsed.to_line()).expect("roundtrip");
            assert_eq!(parsed, reparsed);
            assert_eq!(parsed.dim, "minecraft:over_world");
            assert_eq!(parsed.stream, "lev_el");
            assert_eq!(parsed.at, "a_b.rs:9");
            assert_eq!(parsed.subj, "pos:0,_0,0");
        }

        #[test]
        fn v1_lines_get_case_and_sequential_idx() {
            let text = "case 4\nint 10 a.rs:1\nint 20 a.rs:2\nlong 30 b.rs:1\ncase 5\nint 40 a.rs:3\n";
            let records = parse_lines(text);
            assert_eq!(records.len(), 4);
            assert_eq!((records[0].case, records[0].idx, records[0].stream.as_str()), (4, 0, "legacy"));
            assert_eq!(records[1].idx, 1);
            assert_eq!((records[2].case, records[2].idx), (4, 2));
            assert_eq!((records[3].case, records[3].idx), (5, 0));
            assert!(records.iter().all(|r| r.tick == -1 && r.dim == "-"));
        }

        #[test]
        fn reordered_independent_streams_pass() {
            let a0 = rec(0, 1, "a", 0, "int", "1").to_line();
            let a1 = rec(0, 1, "a", 1, "int", "2").to_line();
            let b0 = rec(0, 1, "b", 0, "int", "9").to_line();
            let b1 = rec(0, 1, "b", 1, "int", "8").to_line();
            // Same per-stream sequences, interleaved differently.
            let oracle = format!("{a0}\n{b0}\n{a1}\n{b1}\n");
            let probe = format!("{b0}\n{b1}\n{a0}\n{a1}\n");
            assert_eq!(verify_lines(&oracle, &probe), Ok(4));
            assert!(first_divergence(&parse_lines(&oracle), &parse_lines(&probe)).is_none());
        }

        #[test]
        fn mismatch_pinpoints_first_by_tick_then_idx() {
            // Stream a diverges late (tick 9), stream b early (tick 2):
            // the pinpoint must be b's record, not the first key.
            let late = rec(0, 9, "a", 5, "int", "oracle");
            let late_probe = rec(0, 9, "a", 5, "int", "probe");
            let early = rec(0, 2, "b", 0, "long", "111");
            let early_probe = rec(0, 2, "b", 0, "long", "222");
            let expected_key = early.key();
            let divergence = first_divergence(&[late, early], &[late_probe, early_probe])
                .expect("divergence");
            assert_eq!(divergence.key, expected_key);
            assert_eq!((divergence.tick, divergence.idx, divergence.reason), (2, 0, "value"));
            assert!(divergence.describe().contains("stream="));
        }

        #[test]
        fn missing_and_duplicate_are_pinpointed() {
            let a0 = rec(0, 3, "a", 0, "int", "1");
            let a1 = rec(0, 3, "a", 1, "int", "2");
            let divergence = first_divergence(&[a0.clone(), a1.clone()], &[a0.clone()])
                .expect("missing");
            assert_eq!((divergence.idx, divergence.reason), (1, "missing-in-probe"));
            assert!(divergence.probe.is_none());

            let divergence = first_divergence(&[a0.clone()], &[a0.clone(), a0.clone()])
                .expect("duplicate");
            assert_eq!((divergence.idx, divergence.reason), (0, "duplicate-idx-probe"));
        }

            #[test]
        fn context_counters_override_and_suppression() {
            capture_start();
            case(3);
            let _guard = enter(7, "minecraft:overworld", "random", "pos:0,0,0", "");
            let first = record_for("legacy", "int", 10, "a.rs:1").expect("record");
            let second = record_for("legacy", "int", 20, "a.rs:2").expect("record");
            assert_eq!((first.case, first.tick, first.idx), (3, 7, 0));
            assert_eq!(second.idx, 1);
            assert_eq!(first.stream, "legacy");
            // A different subject is an independent stream.
            set_subject("pos:1,0,0");
            assert_eq!(record_for("legacy", "int", 30, "a.rs:3").expect("record").idx, 0);
            // Source-kind override names the wrapper's stream.
            let _override = with_stream_override("single-threaded");
            let overridden = record_for("legacy", "int", 40, "a.rs:4").expect("record");
            assert_eq!(overridden.stream, "single-threaded");
            // An explicit context stream beats the override.
            set_stream("level");
            assert_eq!(record_for("legacy", "int", 50, "a.rs:5").expect("record").stream, "level");
            // Suppression consumes no index.
            let _suppressed = suppress();
            assert!(record_for("legacy", "int", 60, "a.rs:6").is_none());
            drop(_suppressed);
            assert_eq!(record_for("legacy", "int", 70, "a.rs:7").expect("record").idx, 1);
            // A new case restarts every stream.
            case(4);
            assert_eq!(record_for("xoroshiro", "long", 80, "a.rs:8").expect("record").idx, 0);
            capture_stop();
        }

        /// A scoped `enter` on an inactive thread keeps the context
        /// untouched and a later capture finds none of the skipped
        /// work (the same gate `draw_for`/`suppress` use). The
        /// inactive half runs only when no `BEICHEN_RNG_TRACE` sink
        /// resolved (feature builds can still have the env set).
        #[test]
        fn inactive_scopes_are_noops() {
            reset_all();
            if !trace_active() {
                {
                    let _ctx = enter(9, "minecraft:overworld", "probe", "pos:1,2,3", "level");
                    let _ov = with_stream_override("single-threaded");
                    let _sup = suppress();
                    // Suppression without a trace is also a no-op for
                    // the counter, so nothing below can record.
                }
                let ctx = context();
                assert_eq!(
                    (ctx.tick, ctx.dim.as_str(), ctx.stream.is_empty()),
                    (-1, "-", true),
                    "an inactive enter must not install a context"
                );
            }
            capture_start();
            let _ctx = enter(4, "minecraft:overworld", "probe", "pos:0,0,0", "level");
            let record = record_for("legacy", "int", 1, "a.rs:1").expect("record");
            assert_eq!((record.stream.as_str(), record.tick), ("level", 4));
            assert_eq!(record.idx, 0);
            capture_stop();
        }

        #[test]
        fn kinds_and_ticks_compared_at_ignored() {
            let oracle = rec(0, 1, "a", 0, "int", "1");
            let mut other = oracle.clone();
            other.at = "totally/different.rs:99".into();
            assert!(first_divergence(&[oracle.clone()], &[other]).is_none());

            let mut ticked = oracle.clone();
            ticked.tick = 2;
            let divergence = first_divergence(&[oracle.clone()], &[ticked]).expect("tick divergence");
            assert_eq!(divergence.reason, "tick");
            assert_eq!(divergence.tick, 1);

            let mut kinded = oracle;
            kinded.kind = "long".into();
            let divergence = first_divergence(&[rec(0, 1, "a", 0, "int", "1")], &[kinded])
                .expect("kind divergence");
            assert_eq!(divergence.reason, "kind");
        }
    }
}

/// `BitRandomSource.FLOAT_MULTIPLIER` (`BitRandomSource`).
pub const FLOAT_MULTIPLIER: f32 = 5.9604645E-8;
/// `BitRandomSource.DOUBLE_MULTIPLIER` (`BitRandomSource`).
pub const DOUBLE_MULTIPLIER: f64 = 1.1102230246251565E-16;

const LCG_MULT: u64 = 25214903917;
const LCG_ADD: u64 = 11;
const LCG_MASK: u64 = (1 << 48) - 1;

/// `RandomSupport.GOLDEN_RATIO_64` (`RandomSupport`).
pub const GOLDEN_RATIO_64: i64 = -7046029254386353131;
/// `RandomSupport.SILVER_RATIO_64` (`RandomSupport`).
pub const SILVER_RATIO_64: i64 = 7640891576956012809;

/// Java `String.hashCode` over UTF-16 code units.
/// Used by `LegacyPositionalRandomFactory.fromHashOf` (`LegacyRandomSource`).
pub fn java_string_hash(s: &str) -> i32 {
    let mut h: i32 = 0;
    for c in s.encode_utf16() {
        h = h.wrapping_mul(31).wrapping_add(c as i32);
    }
    h
}

/// `Mth.getSeed` (`Mth`).
/// `x * 3129871` is 32-bit Java int multiply; `z * 116129781L` is long.
pub fn block_seed(x: i32, y: i32, z: i32) -> i64 {
    let mut seed = (x.wrapping_mul(3129871) as i64)
        ^ (z as i64).wrapping_mul(116129781)
        ^ (y as i64);
    seed = seed
        .wrapping_mul(seed)
        .wrapping_mul(42317861)
        .wrapping_add(seed.wrapping_mul(11));
    seed >> 16
}

// ---------------------------------------------------------------------------
// RandomSupport
// ---------------------------------------------------------------------------

/// `RandomSupport.Seed128bit` (`RandomSupport`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seed128bit {
    pub seed_lo: i64,
    pub seed_hi: i64,
}

impl Seed128bit {
    pub fn new(seed_lo: i64, seed_hi: i64) -> Self {
        Self { seed_lo, seed_hi }
    }

    /// `Seed128bit.xor(long, long)` (`RandomSupport`).
    pub fn xor(self, lo: i64, hi: i64) -> Self {
        Self {
            seed_lo: self.seed_lo ^ lo,
            seed_hi: self.seed_hi ^ hi,
        }
    }

    /// `Seed128bit.mixed` (`RandomSupport`).
    pub fn mixed(self) -> Self {
        Self {
            seed_lo: mix_stafford13(self.seed_lo),
            seed_hi: mix_stafford13(self.seed_hi),
        }
    }
}

/// `RandomSupport.mixStafford13` (`RandomSupport`).
pub fn mix_stafford13(mut z: i64) -> i64 {
    z = (z ^ ((z as u64) >> 30) as i64).wrapping_mul(-4658895280553007687);
    z = (z ^ ((z as u64) >> 27) as i64).wrapping_mul(-7723592293110705685);
    z ^ ((z as u64) >> 31) as i64
}

/// `RandomSupport.upgradeSeedTo128bitUnmixed` (`RandomSupport`).
pub fn upgrade_seed_to_128bit_unmixed(legacy_seed: i64) -> Seed128bit {
    let low = legacy_seed ^ SILVER_RATIO_64;
    let high = low.wrapping_add(GOLDEN_RATIO_64);
    Seed128bit::new(low, high)
}

/// `RandomSupport.upgradeSeedTo128bit` (`RandomSupport`).
pub fn upgrade_seed_to_128bit(legacy_seed: i64) -> Seed128bit {
    upgrade_seed_to_128bit_unmixed(legacy_seed).mixed()
}

/// `RandomSupport.seedFromHashOf` (`RandomSupport`).
/// Guava `Hashing.md5().hashString(input, UTF_8)` then `Longs.fromBytes` (BE).
pub fn seed_from_hash_of(input: &str) -> Seed128bit {
    let hash = md5(input.as_bytes());
    let hash_lo = i64::from_be_bytes(hash[0..8].try_into().unwrap());
    let hash_hi = i64::from_be_bytes(hash[8..16].try_into().unwrap());
    Seed128bit::new(hash_lo, hash_hi)
}

/// `RandomSequences.createSequence` (`RandomSequences`) and `RandomSequence.createSequence`
/// (`RandomSequence`): the seed is the world seed (when `include_world_seed`, else 0) XOR `salt`, upgraded
/// to 128 bits, XORed with the hash of `key` (when `include_sequence_id`).
pub fn named_sequence(key: &str, world_seed: i64, salt: i32, include_world_seed: bool, include_sequence_id: bool) -> XoroshiroRandomSource {
    let seed = (if include_world_seed { world_seed } else { 0 }) ^ i64::from(salt);
    let mut seed128 = upgrade_seed_to_128bit_unmixed(seed);
    if include_sequence_id {
        let key_seed = seed_from_hash_of(key);
        seed128 = seed128.xor(key_seed.seed_lo, key_seed.seed_hi);
    }
    XoroshiroRandomSource::from_seed128(seed128.mixed())
}

/// RFC 1321 MD5. Matches Guava `Hashing.md5()` over raw bytes.
fn md5(data: &[u8]) -> [u8; 16] {
    fn f(x: u32, y: u32, z: u32) -> u32 {
        (x & y) | (!x & z)
    }
    fn g(x: u32, y: u32, z: u32) -> u32 {
        (x & z) | (y & !z)
    }
    fn h(x: u32, y: u32, z: u32) -> u32 {
        x ^ y ^ z
    }
    fn md5_i(x: u32, y: u32, z: u32) -> u32 {
        y ^ (x | !z)
    }

    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            *w = u32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        let mut a = a0;
        let mut b = b0;
        let mut c = c0;
        let mut d = d0;
        for i in 0..64 {
            let (fval, gidx) = if i < 16 {
                (f(b, c, d), i)
            } else if i < 32 {
                (g(b, c, d), (5 * i + 1) % 16)
            } else if i < 48 {
                (h(b, c, d), (3 * i + 5) % 16)
            } else {
                (md5_i(b, c, d), (7 * i) % 16)
            };
            let fval = fval
                .wrapping_add(a)
                .wrapping_add(K[i])
                .wrapping_add(m[gidx]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(fval.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

// ---------------------------------------------------------------------------
// Marsaglia polar gaussian (Math.log / Math.sqrt via libm-equivalent std)
// ---------------------------------------------------------------------------

/// `MarsagliaPolarGaussian` (`MarsagliaPolarGaussian`).
/// `Math.log` / `Math.sqrt` are IEEE operations; `f64::{ln,sqrt}` match HotSpot
/// for the values this sampler produces on this toolchain.
#[derive(Clone, Copy, Debug)]
struct Gaussian {
    next_next: f64,
    have_next: bool,
}

impl Gaussian {
    fn new() -> Self {
        Self {
            next_next: 0.0,
            have_next: false,
        }
    }

    fn reset(&mut self) {
        self.have_next = false;
    }
}

fn gaussian_step(have_next: &mut bool, next_next: &mut f64, x: f64, y: f64) -> Option<f64> {
    if *have_next {
        *have_next = false;
        return Some(*next_next);
    }
    let radius_squared = x * x + y * y;
    if radius_squared >= 1.0 || radius_squared == 0.0 {
        return None;
    }
    let multiplier = (-2.0 * radius_squared.ln() / radius_squared).sqrt();
    *next_next = y * multiplier;
    *have_next = true;
    Some(x * multiplier)
}

// ---------------------------------------------------------------------------
// RandomSource enum
// ---------------------------------------------------------------------------

/// Vanilla `RandomSource` (`RandomSource`).
#[derive(Clone, Copy, Debug)]
pub enum RandomSource {
    Legacy(LegacyRandomSource),
    SingleThreaded(SingleThreadedRandomSource),
    Xoroshiro(XoroshiroRandomSource),
}

impl RandomSource {
    /// `RandomSource.create(long)` → `LegacyRandomSource` (`RandomSource`).
    pub fn create(seed: i64) -> Self {
        Self::Legacy(LegacyRandomSource::new(seed))
    }

    pub fn xoroshiro(seed: i64) -> Self {
        Self::Xoroshiro(XoroshiroRandomSource::new(seed))
    }

    pub fn fork(&mut self) -> Self {
        match self {
            Self::Legacy(r) => r.fork(),
            Self::SingleThreaded(r) => r.fork(),
            Self::Xoroshiro(r) => r.fork(),
        }
    }

    pub fn fork_positional(&mut self) -> PositionalRandomFactory {
        match self {
            Self::Legacy(r) => r.fork_positional(),
            Self::SingleThreaded(r) => r.fork_positional(),
            Self::Xoroshiro(r) => r.fork_positional(),
        }
    }

    pub fn set_seed(&mut self, seed: i64) {
        match self {
            Self::Legacy(r) => r.set_seed(seed),
            Self::SingleThreaded(r) => r.set_seed(seed),
            Self::Xoroshiro(r) => r.set_seed(seed),
        }
    }

    pub fn next_int(&mut self) -> i32 {
        match self {
            Self::Legacy(r) => r.next_int(),
            Self::SingleThreaded(r) => r.next_int(),
            Self::Xoroshiro(r) => r.next_int(),
        }
    }

    /// `RandomSource.nextInt(bound)` / `BitRandomSource.nextInt`.
    pub fn next_int_bound(&mut self, bound: i32) -> i32 {
        match self {
            Self::Legacy(r) => r.next_int_bound(bound),
            Self::SingleThreaded(r) => r.next_int_bound(bound),
            Self::Xoroshiro(r) => r.next_int_bound(bound),
        }
    }

    pub fn next_long(&mut self) -> i64 {
        match self {
            Self::Legacy(r) => r.next_long(),
            Self::SingleThreaded(r) => r.next_long(),
            Self::Xoroshiro(r) => r.next_long(),
        }
    }

    pub fn next_boolean(&mut self) -> bool {
        match self {
            Self::Legacy(r) => r.next_boolean(),
            Self::SingleThreaded(r) => r.next_boolean(),
            Self::Xoroshiro(r) => r.next_boolean(),
        }
    }

    pub fn next_float(&mut self) -> f32 {
        match self {
            Self::Legacy(r) => r.next_float(),
            Self::SingleThreaded(r) => r.next_float(),
            Self::Xoroshiro(r) => r.next_float(),
        }
    }

    pub fn next_double(&mut self) -> f64 {
        match self {
            Self::Legacy(r) => r.next_double(),
            Self::SingleThreaded(r) => r.next_double(),
            Self::Xoroshiro(r) => r.next_double(),
        }
    }

    pub fn next_gaussian(&mut self) -> f64 {
        match self {
            Self::Legacy(r) => r.next_gaussian(),
            Self::SingleThreaded(r) => r.next_gaussian(),
            Self::Xoroshiro(r) => r.next_gaussian(),
        }
    }

    pub fn consume_count(&mut self, rounds: i32) {
        match self {
            Self::Legacy(r) => r.consume_count(rounds),
            Self::SingleThreaded(r) => r.consume_count(rounds),
            Self::Xoroshiro(r) => r.consume_count(rounds),
        }
    }

    /// `BitRandomSource.next(bits)` for LCG sources; xoroshiro uses the
    /// `WorldgenRandom` fallback `(int)(nextLong() >>> 64-bits)`.
    pub fn next_bits(&mut self, bits: u32) -> i32 {
        match self {
            Self::Legacy(r) => r.next(bits),
            Self::SingleThreaded(r) => r.next(bits),
            Self::Xoroshiro(r) => (r.next_long() as u64 >> (64 - bits)) as i32,
        }
    }

    pub fn is_legacy(&self) -> bool {
        matches!(self, Self::Legacy(_) | Self::SingleThreaded(_))
    }
}

// ---------------------------------------------------------------------------
// Legacy / single-threaded LCG
// ---------------------------------------------------------------------------

fn lcg_next(seed: &mut u64, bits: u32) -> i32 {
    *seed = seed.wrapping_mul(LCG_MULT).wrapping_add(LCG_ADD) & LCG_MASK;
    (*seed >> (48 - bits)) as i32
}

#[inline]
fn bit_next_int_bound(next: &mut impl FnMut(u32) -> i32, bound: i32) -> i32 {
    // `BitRandomSource.nextInt` (`BitRandomSource`).
    if bound <= 0 {
        panic!("Bound must be positive");
    }
    if bound & (bound - 1) == 0 {
        return ((bound as i64).wrapping_mul(next(31) as i64) >> 31) as i32;
    }
    loop {
        let sample = next(31);
        let modulo = sample % bound;
        if sample.wrapping_sub(modulo).wrapping_add(bound - 1) >= 0 {
            return modulo;
        }
    }
}

fn bit_next_long(next: &mut impl FnMut(u32) -> i32) -> i64 {
    // `BitRandomSource.nextLong` (`BitRandomSource`): signed add.
    let upper = next(32) as i64;
    let lower = next(32) as i64;
    (upper << 32).wrapping_add(lower)
}

fn bit_next_double(next: &mut impl FnMut(u32) -> i32) -> f64 {
    let upper = next(26) as i64;
    let lower = next(27) as i64;
    let combined = (upper << 27).wrapping_add(lower);
    combined as f64 * DOUBLE_MULTIPLIER
}

/// `LegacyRandomSource` (`LegacyRandomSource`). `Copy` so callers can
/// split-borrow the seed (vanilla `Level.random` is a single instance on the
/// level, and world tick code copies it off the host to avoid double borrows).
#[derive(Clone, Copy, Debug)]
pub struct LegacyRandomSource {
    seed: u64,
    gaussian: Gaussian,
}

impl LegacyRandomSource {
    /// `LegacyRandomSource(long)` (`LegacyRandomSource`).
    pub fn new(seed: i64) -> Self {
        let mut r = Self {
            seed: 0,
            gaussian: Gaussian::new(),
        };
        r.set_seed(seed);
        r
    }

    pub fn set_seed(&mut self, seed: i64) {
        self.seed = (seed as u64 ^ LCG_MULT) & LCG_MASK;
        self.gaussian.reset();
    }

    /// `BitRandomSource.next(bits)` (`LegacyRandomSource`).
    pub fn next(&mut self, bits: u32) -> i32 {
        lcg_next(&mut self.seed, bits)
    }

    #[cfg_attr(feature = "draw-trace", track_caller)]
    pub fn next_int(&mut self) -> i32 {
        let value = self.next(32);
        #[cfg(feature = "draw-trace")]
        draw_trace::draw("int", value);
        value
    }

    // Expose constant bounds to LLVM across crates (e.g. precipitation's
    // nextInt(48)), avoiding a variable divide without changing draw order.
    #[inline]
    #[cfg_attr(feature = "draw-trace", track_caller)]
    pub fn next_int_bound(&mut self, bound: i32) -> i32 {
        let value = bit_next_int_bound(&mut |b| self.next(b), bound);
        #[cfg(feature = "draw-trace")]
        draw_trace::draw("intb", format_args!("{bound}:{value}"));
        value
    }

    #[cfg_attr(feature = "draw-trace", track_caller)]
    pub fn next_long(&mut self) -> i64 {
        let value = bit_next_long(&mut |b| self.next(b));
        #[cfg(feature = "draw-trace")]
        draw_trace::draw("long", value);
        value
    }

    #[cfg_attr(feature = "draw-trace", track_caller)]
    pub fn next_boolean(&mut self) -> bool {
        let value = self.next(1) != 0;
        #[cfg(feature = "draw-trace")]
        draw_trace::draw("bool", value);
        value
    }

    #[cfg_attr(feature = "draw-trace", track_caller)]
    pub fn next_float(&mut self) -> f32 {
        let value = self.next(24) as f32 * FLOAT_MULTIPLIER;
        #[cfg(feature = "draw-trace")]
        draw_trace::draw("float", value.to_bits() as i32);
        value
    }

    #[cfg_attr(feature = "draw-trace", track_caller)]
    pub fn next_double(&mut self) -> f64 {
        let value = bit_next_double(&mut |b| self.next(b));
        #[cfg(feature = "draw-trace")]
        draw_trace::draw("double", value.to_bits() as i64);
        value
    }

    #[cfg_attr(feature = "draw-trace", track_caller)]
    pub fn next_gaussian(&mut self) -> f64 {
        // The constituent `nextDouble` draws are suppressed: the trace
        // records the one public `gauss` draw, like the Java wrapper
        // (whose inner source draws bypass it). A cached value still
        // counts as a public draw on both sides.
        let value = {
            #[cfg(feature = "draw-trace")]
            let _suppressed = draw_trace::suppress();
            if self.gaussian.have_next {
                self.gaussian.have_next = false;
                self.gaussian.next_next
            } else {
                loop {
                    let x = 2.0 * self.next_double() - 1.0;
                    let y = 2.0 * self.next_double() - 1.0;
                    if let Some(v) = gaussian_step(
                        &mut self.gaussian.have_next,
                        &mut self.gaussian.next_next,
                        x,
                        y,
                    ) {
                        break v;
                    }
                }
            }
        };
        #[cfg(feature = "draw-trace")]
        draw_trace::draw("gauss", value.to_bits() as i64);
        value
    }

    pub fn consume_count(&mut self, rounds: i32) {
        for _ in 0..rounds {
            self.next_int();
        }
    }

    pub fn fork(&mut self) -> RandomSource {
        // Untraced, matching the Java wrapper (`fork` is not a draw
        // record there); the seed draw stays off the trace.
        #[cfg(feature = "draw-trace")]
        let _suppressed = draw_trace::suppress();
        RandomSource::Legacy(LegacyRandomSource::new(self.next_long()))
    }

    pub fn fork_positional(&mut self) -> PositionalRandomFactory {
        #[cfg(feature = "draw-trace")]
        let _suppressed = draw_trace::suppress();
        PositionalRandomFactory::legacy(self.next_long())
    }
}

/// `SingleThreadedRandomSource` (`SingleThreadedRandomSource`).
#[derive(Clone, Copy, Debug)]
pub struct SingleThreadedRandomSource {
    inner: LegacyRandomSource,
}

impl SingleThreadedRandomSource {
    pub fn new(seed: i64) -> Self {
        Self {
            inner: LegacyRandomSource::new(seed),
        }
    }

    pub fn set_seed(&mut self, seed: i64) {
        self.inner.set_seed(seed);
    }
    pub fn next(&mut self, bits: u32) -> i32 {
        self.inner.next(bits)
    }
    // Every delegating draw names the `single-threaded` stream (the
    // inner `Legacy` draws would otherwise read `legacy`); an
    // explicit probe stream still wins (see `draw_trace`).
    pub fn next_int(&mut self) -> i32 {
        #[cfg(feature = "draw-trace")]
        let _stream = draw_trace::with_stream_override("single-threaded");
        self.inner.next_int()
    }
    pub fn next_int_bound(&mut self, bound: i32) -> i32 {
        #[cfg(feature = "draw-trace")]
        let _stream = draw_trace::with_stream_override("single-threaded");
        self.inner.next_int_bound(bound)
    }
    pub fn next_long(&mut self) -> i64 {
        #[cfg(feature = "draw-trace")]
        let _stream = draw_trace::with_stream_override("single-threaded");
        self.inner.next_long()
    }
    pub fn next_boolean(&mut self) -> bool {
        #[cfg(feature = "draw-trace")]
        let _stream = draw_trace::with_stream_override("single-threaded");
        self.inner.next_boolean()
    }
    pub fn next_float(&mut self) -> f32 {
        #[cfg(feature = "draw-trace")]
        let _stream = draw_trace::with_stream_override("single-threaded");
        self.inner.next_float()
    }
    pub fn next_double(&mut self) -> f64 {
        #[cfg(feature = "draw-trace")]
        let _stream = draw_trace::with_stream_override("single-threaded");
        self.inner.next_double()
    }
    pub fn next_gaussian(&mut self) -> f64 {
        #[cfg(feature = "draw-trace")]
        let _stream = draw_trace::with_stream_override("single-threaded");
        self.inner.next_gaussian()
    }
    pub fn consume_count(&mut self, rounds: i32) {
        #[cfg(feature = "draw-trace")]
        let _stream = draw_trace::with_stream_override("single-threaded");
        self.inner.consume_count(rounds);
    }
    pub fn fork(&mut self) -> RandomSource {
        #[cfg(feature = "draw-trace")]
        let _suppressed = draw_trace::suppress();
        RandomSource::SingleThreaded(SingleThreadedRandomSource::new(self.next_long()))
    }
    pub fn fork_positional(&mut self) -> PositionalRandomFactory {
        // `SingleThreadedRandomSource.forkPositional` returns Legacy factory
        // (`SingleThreadedRandomSource`).
        #[cfg(feature = "draw-trace")]
        let _suppressed = draw_trace::suppress();
        PositionalRandomFactory::legacy(self.next_long())
    }
}

// ---------------------------------------------------------------------------
// Xoroshiro
// ---------------------------------------------------------------------------

/// `Xoroshiro128PlusPlus` (`Xoroshiro128PlusPlus`).
#[derive(Clone, Copy, Debug)]
pub struct Xoroshiro128PlusPlus {
    seed_lo: i64,
    seed_hi: i64,
}

impl Xoroshiro128PlusPlus {
    /// The two state words, low then high — `Xoroshiro128PlusPlus.CODEC`
    /// writes `LongStream.of(seedLo, seedHi)` (`Xoroshiro128PlusPlus`).
    pub fn seed_words(&self) -> (i64, i64) {
        (self.seed_lo, self.seed_hi)
    }

    pub fn from_seed128(seed: Seed128bit) -> Self {
        Self::new(seed.seed_lo, seed.seed_hi)
    }

    pub fn new(mut seed_lo: i64, mut seed_hi: i64) -> Self {
        if (seed_lo | seed_hi) == 0 {
            seed_lo = GOLDEN_RATIO_64;
            seed_hi = SILVER_RATIO_64;
        }
        Self { seed_lo, seed_hi }
    }

    /// `Xoroshiro128PlusPlus.nextLong` (`Xoroshiro128PlusPlus`).
    pub fn next_long(&mut self) -> i64 {
        let s0 = self.seed_lo as u64;
        let mut s1 = self.seed_hi as u64;
        let result = s0.wrapping_add(s1).rotate_left(17).wrapping_add(s0);
        s1 ^= s0;
        self.seed_lo = (s0.rotate_left(49) ^ s1 ^ (s1 << 21)) as i64;
        self.seed_hi = s1.rotate_left(28) as i64;
        result as i64
    }
}

/// `XoroshiroRandomSource` (`XoroshiroRandomSource`).
#[derive(Clone, Copy, Debug)]
pub struct XoroshiroRandomSource {
    rng: Xoroshiro128PlusPlus,
    gaussian: Gaussian,
}

impl XoroshiroRandomSource {
    pub fn new(seed: i64) -> Self {
        Self::from_seed128(upgrade_seed_to_128bit(seed))
    }

    pub fn from_seed128(seed: Seed128bit) -> Self {
        Self {
            rng: Xoroshiro128PlusPlus::from_seed128(seed),
            gaussian: Gaussian::new(),
        }
    }

    /// The generator's two state words (`Xoroshiro128PlusPlus.CODEC`).
    pub fn seed_words(&self) -> (i64, i64) {
        self.rng.seed_words()
    }

    pub fn from_lo_hi(seed_lo: i64, seed_hi: i64) -> Self {
        Self {
            rng: Xoroshiro128PlusPlus::new(seed_lo, seed_hi),
            gaussian: Gaussian::new(),
        }
    }

    pub fn set_seed(&mut self, seed: i64) {
        self.rng = Xoroshiro128PlusPlus::from_seed128(upgrade_seed_to_128bit(seed));
        self.gaussian.reset();
    }

    #[cfg_attr(feature = "draw-trace", track_caller)]
    pub fn next_int(&mut self) -> i32 {
        let value = self.rng.next_long() as i32;
        #[cfg(feature = "draw-trace")]
        draw_trace::draw_for("xoroshiro", "int", value);
        value
    }

    /// Lemire-method `nextInt(bound)` (`XoroshiroRandomSource`).
    #[cfg_attr(feature = "draw-trace", track_caller)]
    pub fn next_int_bound(&mut self, bound: i32) -> i32 {
        if bound <= 0 {
            panic!("Bound must be positive");
        }
        // The raw `nextInt` steps of the Lemire reduction are
        // suppressed: the trace records the one public `intb` draw,
        // exactly like the Java wrapper around `nextInt(bound)`.
        let value = {
            #[cfg(feature = "draw-trace")]
            let _suppressed = draw_trace::suppress();
            let bound_u = bound as u32 as u64;
            let mut random_bits = self.next_int() as u32 as u64;
            let mut multiplied = random_bits.wrapping_mul(bound_u);
            let mut fractional = multiplied & 0xFFFF_FFFF;
            if fractional < bound_u {
                let remainder = (!bound as u32).wrapping_add(1) % bound as u32;
                let unbiased = remainder as u64;
                while fractional < unbiased {
                    random_bits = self.next_int() as u32 as u64;
                    multiplied = random_bits.wrapping_mul(bound_u);
                    fractional = multiplied & 0xFFFF_FFFF;
                }
            }
            (multiplied >> 32) as i32
        };
        #[cfg(feature = "draw-trace")]
        draw_trace::draw_for("xoroshiro", "intb", format_args!("{bound}:{value}"));
        value
    }

    #[cfg_attr(feature = "draw-trace", track_caller)]
    pub fn next_long(&mut self) -> i64 {
        let value = self.rng.next_long();
        #[cfg(feature = "draw-trace")]
        draw_trace::draw_for("xoroshiro", "long", value);
        value
    }

    #[cfg_attr(feature = "draw-trace", track_caller)]
    pub fn next_boolean(&mut self) -> bool {
        let value = (self.rng.next_long() & 1) != 0;
        #[cfg(feature = "draw-trace")]
        draw_trace::draw_for("xoroshiro", "bool", value);
        value
    }

    fn next_bits(&mut self, bits: u32) -> u64 {
        (self.rng.next_long() as u64) >> (64 - bits)
    }

    #[cfg_attr(feature = "draw-trace", track_caller)]
    pub fn next_float(&mut self) -> f32 {
        let value = self.next_bits(24) as f32 * FLOAT_MULTIPLIER;
        #[cfg(feature = "draw-trace")]
        draw_trace::draw_for("xoroshiro", "float", value.to_bits() as i32);
        value
    }

    #[cfg_attr(feature = "draw-trace", track_caller)]
    pub fn next_double(&mut self) -> f64 {
        let value = self.next_bits(53) as f64 * DOUBLE_MULTIPLIER;
        #[cfg(feature = "draw-trace")]
        draw_trace::draw_for("xoroshiro", "double", value.to_bits() as i64);
        value
    }

    #[cfg_attr(feature = "draw-trace", track_caller)]
    pub fn next_gaussian(&mut self) -> f64 {
        let value = {
            #[cfg(feature = "draw-trace")]
            let _suppressed = draw_trace::suppress();
            if self.gaussian.have_next {
                self.gaussian.have_next = false;
                self.gaussian.next_next
            } else {
                loop {
                    let x = 2.0 * self.next_double() - 1.0;
                    let y = 2.0 * self.next_double() - 1.0;
                    if let Some(v) = gaussian_step(
                        &mut self.gaussian.have_next,
                        &mut self.gaussian.next_next,
                        x,
                        y,
                    ) {
                        break v;
                    }
                }
            }
        };
        #[cfg(feature = "draw-trace")]
        draw_trace::draw_for("xoroshiro", "gauss", value.to_bits() as i64);
        value
    }

    pub fn consume_count(&mut self, rounds: i32) {
        for _ in 0..rounds {
            self.next_long();
        }
    }

    pub fn fork(&mut self) -> RandomSource {
        RandomSource::Xoroshiro(XoroshiroRandomSource::from_lo_hi(
            self.rng.next_long(),
            self.rng.next_long(),
        ))
    }

    pub fn fork_positional(&mut self) -> PositionalRandomFactory {
        PositionalRandomFactory::xoroshiro(self.rng.next_long(), self.rng.next_long())
    }
}

// ---------------------------------------------------------------------------
// PositionalRandomFactory
// ---------------------------------------------------------------------------

/// `PositionalRandomFactory` (`PositionalRandomFactory`).
#[derive(Clone, Copy, Debug)]
pub enum PositionalRandomFactory {
    Legacy { seed: i64 },
    Xoroshiro { seed_lo: i64, seed_hi: i64 },
}

impl PositionalRandomFactory {
    pub fn legacy(seed: i64) -> Self {
        Self::Legacy { seed }
    }

    pub fn xoroshiro(seed_lo: i64, seed_hi: i64) -> Self {
        Self::Xoroshiro { seed_lo, seed_hi }
    }

    /// `at(x, y, z)` (`LegacyRandomSource`, `XoroshiroRandomSource`).
    pub fn at(&self, x: i32, y: i32, z: i32) -> RandomSource {
        let positional = block_seed(x, y, z);
        match *self {
            Self::Legacy { seed } => {
                RandomSource::Legacy(LegacyRandomSource::new(positional ^ seed))
            }
            Self::Xoroshiro { seed_lo, seed_hi } => RandomSource::Xoroshiro(
                XoroshiroRandomSource::from_lo_hi(positional ^ seed_lo, seed_hi),
            ),
        }
    }

    /// `fromHashOf(String)` (`LegacyRandomSource`, `XoroshiroRandomSource`).
    pub fn from_hash_of(&self, name: &str) -> RandomSource {
        match *self {
            Self::Legacy { seed } => {
                let positional = java_string_hash(name) as i64;
                RandomSource::Legacy(LegacyRandomSource::new(positional ^ seed))
            }
            Self::Xoroshiro { seed_lo, seed_hi } => {
                let hashed = seed_from_hash_of(name);
                RandomSource::Xoroshiro(XoroshiroRandomSource::from_seed128(
                    hashed.xor(seed_lo, seed_hi),
                ))
            }
        }
    }

    /// `fromHashOf(Identifier)` — `name.toString()` is `namespace:path`.
    pub fn from_hash_of_id(&self, identifier: &str) -> RandomSource {
        self.from_hash_of(identifier)
    }

    pub fn from_seed(&self, seed: i64) -> RandomSource {
        match *self {
            Self::Legacy { .. } => RandomSource::Legacy(LegacyRandomSource::new(seed)),
            Self::Xoroshiro { seed_lo, seed_hi } => RandomSource::Xoroshiro(
                XoroshiroRandomSource::from_lo_hi(seed ^ seed_lo, seed ^ seed_hi),
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// WorldgenRandom
// ---------------------------------------------------------------------------

/// `WorldgenRandom.Algorithm` (`WorldgenRandom`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorldgenAlgorithm {
    Legacy,
    Xoroshiro,
}

impl WorldgenAlgorithm {
    pub fn new_instance(self, seed: i64) -> RandomSource {
        match self {
            Self::Legacy => RandomSource::create(seed),
            Self::Xoroshiro => RandomSource::xoroshiro(seed),
        }
    }
}

/// `WorldgenRandom` (`WorldgenRandom`).
#[derive(Clone, Copy, Debug)]
pub struct WorldgenRandom {
    inner: RandomSource,
    pub count: i32,
}

// ---------------------------------------------------------------------------
// Draw hook (feature-trace `D` lines)
// ---------------------------------------------------------------------------
//
// The deep feature trace (`crates/worldgen/src/feature/trace.rs`) needs one
// hook per raw `WorldgenRandom.next(bits)` draw, exactly like the Java probe
// patches `WorldgenRandom`.  Installing the hook is a one-way
// switch (trace mode never turns off), so a relaxed atomic load is the only
// cost on the normal path; `MC_RANDOM_SITE` carries the feature call site
// (`#[track_caller]` on the worldgen `FeatureRng` methods) so the trace can
// print `at=` without walking the stack on every draw.

/// `fn(bits, value, count)` — set by `worldgen::feature::trace`, read in [`WorldgenRandom::next`].
static MC_RANDOM_DRAW_HOOK: OnceLock<fn(u32, i32, i32)> = OnceLock::new();
static MC_RANDOM_DRAW_HOOK_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

// The worldgen call site of the next draw, if a `#[track_caller]` caller set it.
thread_local! {
    static MC_RANDOM_SITE: Cell<Option<(&'static str, u32)>> = const { Cell::new(None) };
}

/// Install the `WorldgenRandom.next` draw hook. First call wins.
pub fn set_draw_hook(hook: fn(u32, i32, i32)) {
    let _ = MC_RANDOM_DRAW_HOOK.set(hook);
    MC_RANDOM_DRAW_HOOK_ACTIVE.store(true, std::sync::atomic::Ordering::Release);
}

/// Record the `#[track_caller]` site of the current draw (`file:line`).
#[inline(always)]
pub fn note_site(site: &'static Location<'static>) {
    if MC_RANDOM_DRAW_HOOK_ACTIVE.load(std::sync::atomic::Ordering::Relaxed) {
        MC_RANDOM_SITE.with(|cell| cell.set(Some((site.file(), site.line()))));
    }
}

/// The site recorded by [`note_site`] since the last draw, if any.
pub fn site() -> Option<(&'static str, u32)> {
    MC_RANDOM_SITE.with(|cell| cell.get())
}

#[inline(always)]
fn draw_hook() -> Option<fn(u32, i32, i32)> {
    if MC_RANDOM_DRAW_HOOK_ACTIVE.load(std::sync::atomic::Ordering::Relaxed) {
        MC_RANDOM_DRAW_HOOK.get().copied()
    } else {
        None
    }
}

impl WorldgenRandom {
    pub fn new(inner: RandomSource) -> Self {
        Self { inner, count: 0 }
    }

    /// The wrapped source (`WorldgenRandom.randomSource`). Every `next*` call
    /// delegates to it, so handing it out keeps callers on the same stream —
    /// used by `FossilFeature.place`, which must pass the live source to
    /// `StructurePlaceSettings` (`FossilFeature`) exactly like
    /// vanilla's `WorldgenRandom` (a `RandomSource` subclass) does.
    pub fn inner(&self) -> &RandomSource {
        &self.inner
    }

    /// Mutable view of the wrapped source; see [`Self::inner`].
    pub fn inner_mut(&mut self) -> &mut RandomSource {
        &mut self.inner
    }

    /// The wrapped `LegacyRandomSource` when the source is legacy-backed
    /// (`WorldgenRandom` on `LegacyRandomSource`). Worldgen spawn code
    /// (`NaturalSpawner.spawnMobsForChunkGeneration`) takes the concrete
    /// legacy source; the seed state is the same object `setDecorationSeed`
    /// seeded (`WorldgenRandom.setDecorationSeed` delegates its `setSeed`).
    pub fn legacy_mut(&mut self) -> Option<&mut LegacyRandomSource> {
        match &mut self.inner {
            RandomSource::Legacy(r) => Some(r),
            _ => None,
        }
    }

    /// `WorldgenRandom.next(bits)` (`WorldgenRandom`).
    pub fn next(&mut self, bits: u32) -> i32 {
        self.count += 1;
        // One `bitsN` record per counted raw draw (the same unit the
        // feature-trace hook sees); the inner source's own public
        // draw (the xoroshiro fallback's `nextLong`) is suppressed.
        let value = {
            #[cfg(feature = "draw-trace")]
            let _suppressed = draw_trace::suppress();
            if self.inner.is_legacy() {
                self.inner.next_bits(bits)
            } else {
                (self.inner.next_long() as u64 >> (64 - bits)) as i32
            }
        };
        #[cfg(feature = "draw-trace")]
        draw_trace::draw_for("worldgen", format_args!("bits{bits}"), value);
        if let Some(hook) = draw_hook() {
            hook(bits, value, self.count);
        }
        value
    }

    pub fn next_int(&mut self) -> i32 {
        self.next(32)
    }

    pub fn next_int_bound(&mut self, bound: i32) -> i32 {
        bit_next_int_bound(&mut |b| self.next(b), bound)
    }

    pub fn next_long(&mut self) -> i64 {
        bit_next_long(&mut |b| self.next(b))
    }

    /// `BitRandomSource.nextBoolean` (`next(1) != 0`), the method a piece
    /// reaches on the `WorldgenRandom` it is handed (`WorldgenRandom extends
    /// LegacyRandomSource`): the top bit of one counted draw, not the
    /// Xoroshiro `nextBoolean` low bit.
    pub fn next_boolean(&mut self) -> bool {
        self.next(1) != 0
    }

    pub fn next_double(&mut self) -> f64 {
        bit_next_double(&mut |b| self.next(b))
    }

    pub fn next_float(&mut self) -> f32 {
        self.next(24) as f32 * FLOAT_MULTIPLIER
    }

    pub fn set_seed(&mut self, seed: i64) {
        self.inner.set_seed(seed);
    }

    pub fn fork(&mut self) -> RandomSource {
        self.inner.fork()
    }

    pub fn fork_positional(&mut self) -> PositionalRandomFactory {
        self.inner.fork_positional()
    }

    pub fn consume_count(&mut self, rounds: i32) {
        for _ in 0..rounds {
            self.next_int();
        }
    }

    /// `setDecorationSeed` (`WorldgenRandom`).
    pub fn set_decoration_seed(&mut self, seed: i64, chunk_x: i32, chunk_z: i32) -> i64 {
        self.set_seed(seed);
        let x_scale = self.next_long() | 1;
        let z_scale = self.next_long() | 1;
        let result = (chunk_x as i64)
            .wrapping_mul(x_scale)
            .wrapping_add((chunk_z as i64).wrapping_mul(z_scale))
            ^ seed;
        self.set_seed(result);
        result
    }

    /// `setFeatureSeed` (`WorldgenRandom`).
    pub fn set_feature_seed(&mut self, seed: i64, index: i32, step: i32) {
        let result = seed
            .wrapping_add(index as i64)
            .wrapping_add(10000i64.wrapping_mul(step as i64));
        self.set_seed(result);
    }

    /// `setLargeFeatureSeed` (`WorldgenRandom`).
    pub fn set_large_feature_seed(&mut self, seed: i64, chunk_x: i32, chunk_z: i32) {
        self.set_seed(seed);
        let x_scale = self.next_long();
        let z_scale = self.next_long();
        let result = (chunk_x as i64).wrapping_mul(x_scale)
            ^ (chunk_z as i64).wrapping_mul(z_scale)
            ^ seed;
        self.set_seed(result);
    }

    /// `setLargeFeatureWithSalt` (`WorldgenRandom`).
    pub fn set_large_feature_with_salt(&mut self, seed: i64, x: i32, z: i32, blend: i32) {
        let result = (x as i64)
            .wrapping_mul(341873128712)
            .wrapping_add((z as i64).wrapping_mul(132897987541))
            .wrapping_add(seed)
            .wrapping_add(blend as i64);
        self.set_seed(result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_abc() {
        let h = md5(b"abc");
        assert_eq!(
            h,
            [
                0x90, 0x01, 0x50, 0x98, 0x3c, 0xd2, 0x4f, 0xb0, 0xd6, 0x96, 0x3f, 0x7d, 0x28, 0xe1,
                0x7f, 0x72
            ]
        );
    }

    #[test]
    fn java_hash_octave() {
        assert_eq!(java_string_hash("octave_-7"), {
            let mut h = 0i32;
            for c in "octave_-7".encode_utf16() {
                h = h.wrapping_mul(31).wrapping_add(c as i32);
            }
            h
        });
    }

    #[test]
    fn lcg_set_seed_roundtrip() {
        let mut r = LegacyRandomSource::new(1);
        let a = r.next_int();
        r.set_seed(1);
        assert_eq!(a, r.next_int());
    }

    /// With the feature on, every non-Legacy source records under its
    /// own stream name, `fork` records nothing, and a probe-set
    /// context (`level`) overrides the source kind.
    #[cfg(feature = "draw-trace")]
    #[test]
    fn draw_trace_captures_non_legacy_streams() {
        draw_trace::capture_start();
        let _ctx = draw_trace::enter(5, "minecraft:the_nether", "probe", "chunk:1,2", "");
        let mut xoroshiro = XoroshiroRandomSource::new(42);
        let _ = xoroshiro.next_int_bound(10);
        let _ = xoroshiro.next_gaussian();
        let mut single = SingleThreadedRandomSource::new(42);
        let _ = single.next_long();
        let mut game = GameRng::from_seed(42);
        let _ = game.next_u64();
        let mut worldgen = WorldgenRandom::new(RandomSource::xoroshiro(42));
        let _ = worldgen.next_int();
        let records = draw_trace::capture_stop();
        let streams: Vec<(&str, &str, u64)> = records
            .iter()
            .map(|r| (r.stream.as_str(), r.kind.as_str(), r.idx))
            .collect();
        assert_eq!(
            streams,
            [
                ("xoroshiro", "intb", 0),
                ("xoroshiro", "gauss", 1),
                ("single-threaded", "long", 0),
                ("game", "u64", 0),
                ("worldgen", "bits32", 0),
            ]
        );
        assert!(records.iter().all(|r| r.tick == 5 && r.dim == "minecraft:the_nether"));
        // Same seed, same xoroshiro stream: replay matches exactly,
        // and `fork` (untraced on both sides) adds no record.
        draw_trace::capture_start();
        let _replay_ctx = draw_trace::enter(5, "minecraft:the_nether", "probe", "chunk:1,2", "");
        let mut replay = XoroshiroRandomSource::new(42);
        let _ = replay.next_int_bound(10);
        let _ = replay.next_gaussian();
        let _forked = replay.fork();
        let replay_records = draw_trace::capture_stop();
        // Compare without `at` (the call-site lines differ by design).
        let fingerprint = |rs: &[draw_trace::DrawRecord]| {
            rs.iter()
                .map(|r| (r.stream.clone(), r.kind.clone(), r.val.clone(), r.idx, r.tick))
                .collect::<Vec<_>>()
        };
        assert_eq!(fingerprint(&replay_records), fingerprint(&records[..2]));
        // An explicit probe stream overrides the source kind.
        draw_trace::capture_start();
        let _level = draw_trace::enter(5, "minecraft:the_nether", "probe", "chunk:1,2", "level");
        let _ = XoroshiroRandomSource::new(42).next_long();
        let level_records = draw_trace::capture_stop();
        assert_eq!(level_records[0].stream, "level");
        assert_eq!(level_records[0].idx, 0);
        // Tracing on or off changes nothing about the values drawn:
        // the inactive fast path must not consume or skip draws.
        draw_trace::reset_all();
        let mut plain = GameRng::from_seed(42);
        let plain_values: Vec<u64> = (0..4).map(|_| plain.next_u64()).collect();
        draw_trace::capture_start();
        let mut traced = GameRng::from_seed(42);
        let traced_values: Vec<u64> = (0..4).map(|_| traced.next_u64()).collect();
        let game_records = draw_trace::capture_stop();
        assert_eq!(plain_values, traced_values);
        assert_eq!(game_records.len(), 4);
        assert!(game_records.iter().all(|r| r.kind == "u64" && r.stream == "game"));
    }
}
