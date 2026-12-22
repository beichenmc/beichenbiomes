//! beichen-profiler tests: tree aggregation on a synthetic profile, the
//! three `beichen-profile/1` writers, and (Linux only) a live sampling run
//! against a thread spinning in a named function.

use beichen_profiler::*;

fn frame(name: &str, source: &str) -> Frame {
    Frame {
        name: name.into(),
        source: source.into(),
    }
}

/// Stacks are callee-first (the sampler's PC order).
fn stack(frames: &[&str], count: u64) -> (Vec<Frame>, u64) {
    (
        frames.iter().map(|f| frame(f, "beichen_server")).collect(),
        count,
    )
}

/// The live tests share the process-wide slot table, the single-session gate
/// and `debug_rings_live`, so they must not overlap.
#[cfg(all(
    feature = "signal-sampler",
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
static LIVE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn disabled_signal_sampler_returns_clean_error() {
    if !signal_sampler_compiled() {
        assert!(Session::start(SamplerConfig::default()).is_err());
        assert!(capture_tick_stack().is_err());
    }
}

#[test]
fn tree_aggregation() {
    let stacks = vec![
        stack(&["leaf_a", "mid", "root"], 3),
        stack(&["leaf_b", "mid", "root"], 2),
        stack(&["leaf_a", "root2"], 1),
    ];
    let tree = build_tree(&stacks);
    assert_eq!(tree.total, 6);
    // Roots sorted by total desc: root (5), then root2 (1).
    assert_eq!(tree.roots.len(), 2);
    assert_eq!(tree.roots[0].name, "root");
    assert_eq!(tree.roots[0].total_samples, 5);
    assert_eq!(tree.roots[1].name, "root2");
    assert_eq!(tree.roots[1].total_samples, 1);

    let mid = &tree.roots[0].children[0];
    assert_eq!(mid.name, "mid");
    assert_eq!(mid.total_samples, 5);
    assert_eq!(mid.self_samples, 0);
    // Children sorted by total desc: leaf_a (3), leaf_b (2).
    assert_eq!(mid.children[0].name, "leaf_a");
    assert_eq!(mid.children[0].self_samples, 3);
    assert_eq!(mid.children[1].name, "leaf_b");
    assert_eq!(mid.children[1].self_samples, 2);

    let leaf_a2 = &tree.roots[1].children[0];
    assert_eq!(leaf_a2.name, "leaf_a");
    assert_eq!(leaf_a2.self_samples, 1);

    assert_eq!(tree.self_samples_of("leaf_a"), 4);
    assert_eq!(tree.self_samples_of("mid"), 0);
}

/// A profile shaped like a short real session.
fn synthetic_input() -> ReportInput {
    let stacks = vec![
        stack(
            &["beichen_server::mobs::tick", "beichen_server::tick", "main"],
            40,
        ),
        stack(
            &[
                "beichen_server::chunks::load",
                "beichen_server::tick",
                "main",
            ],
            20,
        ),
        stack(
            &[
                "plugin:uhc::on_tick",
                "beichen_server::plugins::hook",
                "beichen_server::tick",
                "main",
            ],
            25,
        ),
        stack(&["__poll", "epoll_wait"], 5),
    ];
    let mut input = ReportInput {
        meta: Meta {
            id: "test-profile".into(),
            server_sha: "deadbeef".into(),
            mc_version: "26.3".into(),
            started_utc: "2025-11-07T12:00:00Z".into(),
            duration_ms: 20_000,
            interval_us: 4_000,
            threads: "tick".into(),
            only_ticks_over_ms: None,
            comment: "synthetic".into(),
            players: 4,
            entities: 1200,
            chunks_loaded: 900,
            view_distance: 8,
            simulation_distance: 6,
            base: "purpur".into(),
            plugins: vec![PluginMeta {
                name: "uhc".into(),
                wasm_bytes: 42_000,
            }],
            host: HostMeta {
                cpu_model: "test cpu".into(),
                cores: 8,
                mem_total_mb: 16_384,
            },
            rss_mb: 2_048,
            symbols: "dwarf".into(),
            dropped_samples: 0,
            truncated_stacks_pct: 0.0,
        },
        ticks: (1..=400u64)
            .map(|t| (t, 45_000 + t % 7 * 3_000, 40_000, 4))
            .collect(),
        phases: vec![
            PhaseRec {
                id: 17,
                name: "entities".into(),
                wall_ms_avg: 18.0,
                wall_ms_max: 80.0,
                cpu_ms_avg: 16.0,
                blocked_ms_avg: 1.0,
                pct: 40.0,
            },
            PhaseRec {
                id: 8,
                name: "chunk_io".into(),
                wall_ms_avg: 5.0,
                wall_ms_max: 20.0,
                cpu_ms_avg: 1.0,
                blocked_ms_avg: 3.5,
                pct: 11.0,
            },
        ],
        spikes: vec![SpikeRec {
            tick: 380,
            wall_ms: 210.0,
            cpu_ms: 150.0,
            runq_ms: 5.0,
            blocked_ms: 55.0,
            dominant_phase: "entities".into(),
            phases: [("entities".to_string(), 180.0_f64)].into_iter().collect(),
            players: 4,
            entities: 1200,
            pending_io: 2,
            tree: None,
        }],
        plugins: vec![PluginRec {
            name: "uhc".into(),
            calls: 400,
            guest_cpu_ms: 12.0,
            guest_wall_ms: 14.0,
            host_ms: 3.0,
            by_entry: vec![EntryRec {
                entry: "on_tick".into(),
                calls: 400,
                guest_ms: 14.0,
            }],
            by_import: vec![ImportRec {
                import: "broadcast".into(),
                calls: 12,
                ms: 1.5,
            }],
        }],
        phase_names: vec!["entities".into(), "chunk_io".into()],
        ..ReportInput::default()
    };
    input.profile = Profile {
        threads: vec![ThreadProfile {
            name: "tick".into(),
            tid: 1234,
            samples: 90,
            tree: build_tree(&stacks),
        }],
        slow_ticks: vec![SlowTick {
            tick: 380,
            wall_ns: 210_000_000,
            tree: build_tree(&stacks[..1]),
        }],
        dropped_samples: 0,
        truncated_stacks_pct: 0.0,
        symbols: Symbols::Dwarf,
        interval_us: 4_000,
        started_ms: 1_763_160_000_000,
        duration_ms: 20_000,
    };
    input
}

#[test]
fn json_writer() {
    let input = synthetic_input();
    let mut buf = Vec::new();
    write_json(&input, &mut buf).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&buf).unwrap();
    assert_eq!(v["format"], "beichen-profile/1");
    assert_eq!(v["meta"]["id"], "test-profile");
    assert_eq!(v["meta"]["threads"], "tick");
    assert!(v["tps"]["s1"].as_f64().unwrap() > 0.0);
    assert_eq!(v["ticks"].as_array().unwrap().len(), 400);
    assert_eq!(v["phases"].as_array().unwrap().len(), 2);
    assert_eq!(v["spikes"].as_array().unwrap().len(), 1);

    // Tree nodes are [string_index, self, total, children].
    let tree = &v["threads"][0]["tree"];
    let roots = tree.as_array().unwrap();
    assert_eq!(roots.len(), 2);
    let strings = v["strings"].as_array().unwrap();
    let main_idx = roots[0][0].as_u64().unwrap() as usize;
    assert_eq!(strings[main_idx], "main");
    assert_eq!(roots[0][2].as_u64().unwrap(), 85); // total
    assert_eq!(v["frame_source"].as_array().unwrap().len(), strings.len());
    assert!(
        v["sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s == "beichen_server")
    );
}

#[test]
fn markdown_writer() {
    let input = synthetic_input();
    let mut buf = Vec::new();
    write_markdown(&input, &mut buf).unwrap();
    let text = String::from_utf8(buf).unwrap();
    assert!(text.lines().count() <= 400, "markdown over 400 lines");
    for section in [
        "## Findings",
        "## MSPT",
        "## Phases",
        "Top 40 frames by self time",
        "call tree",
        "## Plugins",
        "## Slowest ticks",
        "## Threads",
    ] {
        assert!(text.contains(section), "missing section {section:?}");
    }
    // The fixed findings rules must flag the 40% phase.
    assert!(text.contains("entities` = 40.0%"));
    // Frame names show up in the tables.
    assert!(text.contains("beichen_server::mobs::tick"));
}

/// A profile shaped like a real `--thread all` capture: every thread has
/// ~the same wall-clock sample count because most are parked, the tick
/// thread sleeps between ticks in `syscall`, and the heaviest plugin sits
/// last in input order. No host names or addresses — generic shapes only.
fn real_shape_input() -> ReportInput {
    let parked = |name: &str, tid: u64, samples: u64| ThreadProfile {
        name: name.into(),
        tid,
        samples,
        tree: build_tree(&[stack(&["syscall", "futex_wait", "thread_start"], samples)]),
    };
    let mut input = synthetic_input();
    input.meta.threads = "all".into();
    input.meta.plugins = (0..12)
        .map(|i| PluginMeta {
            name: format!("plugin_{i:02}"),
            wasm_bytes: 1024,
        })
        .collect();
    input.plugins = (0..12)
        .map(|i| PluginRec {
            name: format!("plugin_{i:02}"),
            calls: 10,
            guest_cpu_ms: (i as f64 + 1.0) * 100.0,
            guest_wall_ms: (i as f64 + 1.0) * 110.0,
            host_ms: 1.0,
            by_entry: vec![EntryRec {
                entry: "on_tick".into(),
                calls: 10,
                guest_ms: 5.0,
            }],
            by_import: vec![],
        })
        .collect();
    // Heaviest plugin last in input order: the old take(8) dropped it.
    input.plugins[11].name = "plugin_heaviest".into();
    input.profile.threads = vec![
        parked("chunk-io-0", 200, 10_000),
        parked("chunk-gen-1", 201, 10_000),
        ThreadProfile {
            name: "tick".into(),
            tid: 113,
            samples: 10_000,
            tree: build_tree(&[
                // Inter-tick sleep inside run_loop: 80% of the tick thread.
                stack(&["syscall", "run_loop", "main_loop"], 8_000),
                // Active tick work: 20% of the tick thread, 75% of it hot_leaf.
                stack(
                    &[
                        "hot_leaf",
                        "dispatch_system",
                        "<beichen_server::server::Server>::tick",
                        "run_loop",
                        "main_loop",
                    ],
                    1_500,
                ),
                stack(
                    &[
                        "other_leaf",
                        "<beichen_server::server::Server>::tick",
                        "run_loop",
                        "main_loop",
                    ],
                    500,
                ),
            ]),
        },
    ];
    input
}

fn section<'a>(text: &'a str, start: &str, end: &str) -> &'a str {
    let s = text.find(start).unwrap_or_else(|| panic!("missing section {start:?}"));
    let e = if end.is_empty() {
        text.len()
    } else {
        text[s..].find(end).map(|i| s + i).unwrap_or(text.len())
    };
    &text[s..e]
}

#[test]
fn markdown_scopes_to_server_tick_under_thread_all() {
    let input = real_shape_input();
    let mut buf = Vec::new();
    write_markdown(&input, &mut buf).unwrap();
    let text = String::from_utf8(buf).unwrap();
    assert!(text.lines().count() <= 400, "markdown over 400 lines");
    assert!(text.contains("sampling=wall-clock"), "header must label sampling");
    assert!(text.contains("## Active tick work"));
    assert!(
        text.contains("Server::tick subtree on thread `tick` (tid 113)"),
        "scope label missing:\n{text}"
    );
    assert!(text.contains("2000 samples"), "active sample count missing");

    // Findings are scoped: the parked `syscall` frame (95%+ of all-thread
    // sampled wall) must not appear there; the active hot leaf must.
    let findings = section(&text, "## Findings", "## MSPT");
    assert!(!findings.contains("syscall"), "findings leaked parked frame:\n{findings}");
    assert!(
        findings.contains("hot_leaf` = 75.0% of active tick sampled wall"),
        "scoped finding missing:\n{findings}"
    );

    // Top self table is scoped to active work with the wall label.
    let top_self = section(&text, "Top 40 frames by self time", "Top 40 frames by total time");
    assert!(top_self.contains("sampled wall ms"));
    assert!(top_self.contains("hot_leaf"));
    assert!(!top_self.contains("syscall"), "top self leaked parked frame:\n{top_self}");

    // Call tree shows the Server::tick subtree, not the inter-tick sleep.
    let tree = section(&text, "call tree", "## Plugins");
    assert!(tree.contains("Server>::tick"), "tree missing Server::tick:\n{tree}");
    assert!(!tree.contains("syscall"), "tree leaked inter-tick sleep:\n{tree}");

    // Plugins: every plugin listed, heaviest (last in input) first.
    let plugins = section(&text, "## Plugins", "## Threads");
    for i in 0..11 {
        assert!(plugins.contains(&format!("plugin_{i:02}")), "plugin_{i:02} missing");
    }
    let heavy = plugins.find("plugin_heaviest").unwrap();
    let small = plugins.find("plugin_00").unwrap();
    assert!(heavy < small, "plugins not sorted by guest cpu desc:\n{plugins}");

    // All-thread access retained: parked workers listed, tick pinned first.
    let threads = section(&text, "## Threads", "");
    assert!(threads.contains("chunk-io-0"), "worker thread missing:\n{threads}");
    assert!(
        threads.find("| tick |").unwrap() < threads.find("| chunk-io-0 |").unwrap(),
        "tick thread not pinned first:\n{threads}"
    );
}

#[test]
fn markdown_falls_back_when_no_server_tick_frame() {
    // synthetic_input's tick thread has `beichen_server::tick` free-fn frames
    // but no `Server::tick` receiver frame: the report must fall back to the
    // whole tick-thread tree instead of showing nothing.
    let input = synthetic_input();
    let mut buf = Vec::new();
    write_markdown(&input, &mut buf).unwrap();
    let text = String::from_utf8(buf).unwrap();
    assert!(text.contains("## Active tick work"));
    assert!(
        text.contains("fallback: no Server::tick frame found"),
        "fallback label missing:\n{text}"
    );
    assert!(text.contains("beichen_server::mobs::tick"));
}

#[test]
fn json_reader_regenerates_markdown_from_raw_json() {
    let input = real_shape_input();
    let mut buf = Vec::new();
    write_json(&input, &mut buf).unwrap();
    let json = String::from_utf8(buf).unwrap();

    let back = report_input_from_json(&json).unwrap();
    assert_eq!(back.meta.id, input.meta.id);
    assert_eq!(back.profile.threads.len(), 3);
    assert_eq!(back.plugins.len(), 12);
    let tick = back.profile.tick_thread().unwrap();
    assert_eq!(tick.name, "tick");
    assert!(tick.tree.self_samples_of("hot_leaf") >= 1_500);

    let mut md = Vec::new();
    write_markdown(&back, &mut md).unwrap();
    let text = String::from_utf8(md).unwrap();
    assert!(text.contains("## Active tick work"));
    assert!(text.contains("Server::tick subtree"));
    assert!(text.contains("plugin_heaviest"));

    // Raw JSON stays the record: re-writing it yields the same threads/meta.
    let mut buf2 = Vec::new();
    write_json(&back, &mut buf2).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&buf2).unwrap();
    assert_eq!(v["format"], "beichen-profile/1");
    assert_eq!(v["threads"].as_array().unwrap().len(), 3);
    assert!(v["strings"].as_array().unwrap().iter().any(|s| s == "hot_leaf"));
}

#[test]
fn json_reader_rejects_bad_format_and_dangling_strings() {
    assert!(report_input_from_json("{\"format\":\"other/9\"}").is_err());
    assert!(report_input_from_json("not json").is_err());
    let input = real_shape_input();
    let mut buf = Vec::new();
    write_json(&input, &mut buf).unwrap();
    let mut v: serde_json::Value = serde_json::from_slice(&buf).unwrap();
    v["threads"][0]["tree"][0][0] = serde_json::json!(999_999);
    assert!(report_input_from_json(&v.to_string()).is_err());
}

#[test]
fn html_writer() {
    let input = synthetic_input();
    let mut buf = Vec::new();
    write_html(&input, &mut buf).unwrap();
    let text = String::from_utf8(buf).unwrap();
    assert!(text.contains("<script type=\"application/json\" id=\"profile-data\">"));
    assert!(text.contains("beichen-profile/1"));
    // JSON inside <script> may not contain a raw "</".
    let start = text.find("id=\"profile-data\"").unwrap();
    let end = text[start..].find("</script>").unwrap() + start;
    assert!(
        !text[start..end].contains("</"),
        "unescaped </ in profile data"
    );
}

#[cfg(all(
    feature = "signal-sampler",
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod live {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    static STOP: AtomicBool = AtomicBool::new(false);
    static READY: AtomicBool = AtomicBool::new(false);

    /// Busy-spin until `STOP`; `#[inline(never)]` keeps it a real frame.
    #[inline(never)]
    fn profiler_test_spin() {
        let mut x: u64 = 0;
        while !STOP.load(Ordering::Relaxed) {
            for _ in 0..1_000 {
                x = std::hint::black_box(x.wrapping_add(1));
            }
        }
        std::hint::black_box(x);
    }

    /// Match a frame by its last path segment: demangled names carry the
    /// crate path (`profiler::live::profiler_test_spin`) and a symbolizer
    /// may still append `::h<hash>` when it cannot demangle.
    fn count_named(node: &Node, needle: &str) -> u64 {
        fn last_segment(name: &str) -> &str {
            name.rsplit("::").next().unwrap_or(name)
        }
        node.children
            .iter()
            .map(|c| count_named(c, needle))
            .sum::<u64>()
            + if last_segment(&node.name) == needle {
                node.total_samples
            } else {
                0
            }
    }

    /// Names of the frames with the most self samples, highest first.
    fn top_self_frames(tree: &FrameTree, n: usize) -> Vec<String> {
        fn walk(node: &Node, out: &mut Vec<(u64, String)>) {
            if node.self_samples > 0 {
                out.push((node.self_samples, node.name.clone()));
            }
            for c in &node.children {
                walk(c, out);
            }
        }
        let mut all = Vec::new();
        for root in &tree.roots {
            walk(root, &mut all);
        }
        all.sort_by(|a, b| b.0.cmp(&a.0));
        all.truncate(n);
        all.into_iter()
            .map(|(n, name)| format!("{name} ({n})"))
            .collect()
    }

    /// Spin `profiler_test_spin` on a thread registered as "tick" for 300 ms
    /// while a session samples it at 2 ms: the tree must hold ≥ 50 samples
    /// of that function.
    #[test]
    fn live_sampling_finds_spin_function() {
        let _live = LIVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let spinner = std::thread::Builder::new()
            .name("tick".into())
            .spawn(|| {
                register_current_thread("tick");
                READY.store(true, Ordering::Release);
                profiler_test_spin();
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !READY.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(READY.load(Ordering::Acquire), "spinner never registered");

        let session = Session::start(SamplerConfig {
            interval_us: 2_000,
            ..SamplerConfig::default()
        })
        .expect("Session::start");
        std::thread::sleep(Duration::from_millis(300));
        // One diagnostic capture is a single frame-pointer walk: when it lands in
        // a leaf's prologue (here `black_box`, before it pushes its frame
        // pointer) the walk skips the caller frame, as any FP unwinder does
        // (gate wa1120b saw `black_box` → `{closure}` with no spinner frame).
        // Take a few captures and require the spinner in one of them; the
        // ≥ 50-sample check on the session below stays exact.
        let mut captured = Vec::new();
        for _ in 0..20 {
            captured = capture_tick_stack().expect("diagnostic capture during sampling");
            if captured.iter().any(|f| f.name.contains("profiler_test_spin")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(captured.iter().any(|f| f.name.contains("profiler_test_spin")),
            "diagnostic capture finds the sampled spinner in one of 20 captures: {captured:?}");
        let profile = session.stop();

        STOP.store(true, Ordering::Release);
        spinner.join().unwrap();

        let thread = profile
            .threads
            .iter()
            .find(|t| t.name == "tick")
            .expect("no tick thread in profile");
        assert!(
            thread.samples >= 50,
            "expected ≥ 50 samples, got {}",
            thread.samples
        );
        let hits: u64 = thread
            .tree
            .roots
            .iter()
            .map(|n| count_named(n, "profiler_test_spin"))
            .sum();
        let top = top_self_frames(&thread.tree, 15).join(", ");
        assert!(
            hits >= 50,
            "profiler_test_spin should own ≥ 50 samples, got {hits} (tree total {}; top self frames: {top})",
            thread.tree.total
        );
    }

    #[inline(never)]
    fn diagnostic_spin(stop: &AtomicBool) {
        while !stop.load(Ordering::Relaxed) {
            std::hint::spin_loop();
        }
    }

    /// Interrupt code holding a userspace mutex with no active Session.
    /// The handler must not acquire the interrupted code's lock or allocate.
    #[test]
    fn diagnostic_capture_without_session_while_mutex_held() {
        let _live = LIVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let (ready, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            register_current_thread("tick");
            let mutex = std::sync::Mutex::new(());
            let _held = mutex.lock().unwrap();
            ready.send(()).unwrap();
            diagnostic_spin(&stop_thread);
        });
        rx.recv().unwrap();
        // One capture is a single frame-pointer walk of the tick thread, which is spinning; under load the signal can land
        // while it is in a syscall or an unpark, and the walk then shows that frame instead of the spinner (4 of 5 reruns
        // passed before this bound). Take up to 20 captures and require the held-lock spinner in one of them, as the
        // session test above does.
        let mut captured = Vec::new();
        for _ in 0..20 {
            captured = capture_tick_stack().expect("one-shot capture");
            if captured.iter().any(|f| f.name.contains("diagnostic_spin")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        stop.store(true, Ordering::Release);
        thread.join().unwrap();
        assert!(captured.iter().any(|f| f.name.contains("diagnostic_spin")),
            "diagnostic stack retains the held-lock spinner in one of 20 captures: {captured:?}");
    }
}

/// Registration must not allocate a sample ring: `Session::start` publishes
/// exactly the rings it needs and `stop` frees them again.
#[cfg(all(
    feature = "signal-sampler",
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    debug_assertions
))]
#[test]
fn registration_allocates_no_ring() {
    let _live = LIVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(debug_rings_live(), 0, "rings before any registration");

    // Register this test thread under a name no session selects, then check
    // the counter stays flat.
    register_current_thread("profiler-test-idle");
    assert_eq!(
        debug_rings_live(),
        0,
        "register_current_thread must not allocate a ring"
    );

    let session = Session::start(SamplerConfig {
        interval_us: 1_000,
        ..SamplerConfig::default()
    })
    .expect("session on the registered test thread");
    assert_eq!(
        debug_rings_live(),
        1,
        "start publishes exactly one ring per selected thread"
    );

    let profile = session.stop();
    assert_eq!(debug_rings_live(), 0, "stop unpublishes and frees the ring");
    assert!(profile.interval_us >= 50);
}
