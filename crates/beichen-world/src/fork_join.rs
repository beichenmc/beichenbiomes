//! Persistent low-latency spin-then-futex fork-join pool for Tier 2 intra-tick
//! parallelism.
//!
//! Designed specifically for Minecraft's 50 ms tick cadence where the tick thread
//! forks 4–6 brief read/compute phases per tick (random ticks, spawning census,
//! spawn candidate walk, mob AI/physics, entity-sync framing) and then sleeps
//! until the next tick:
//!
//! - **1 caller + `N - 1` persistent workers:** the calling tick thread executes
//!   as participant `0` immediately while background workers `1..N` run their
//!   partitions — zero wasted tick-thread idle time and zero oversubscription.
//! - **Zero per-dispatch heap allocation:** job function pointer, type-erased
//!   context pointer, and per-participant cache-line-padded `WorkerRange`s live
//!   inline inside the pool.
//! - **Spin-then-futex wakeup (no `sched_yield`):** between intra-tick phases,
//!   workers spin with `core::hint::spin_loop()` for ~150 µs (`< 3 µs` wakeup
//!   latency); once the spin window expires — or immediately when the tick
//!   thread calls [`ForkJoinPool::park_until_next_tick`] at tick end — workers
//!   park cleanly on a `parking_lot::Condvar` (Linux futex) so idle CPU stays
//!   near zero.
//! - **Dynamic range stealing:** each participant drains its own contiguous
//!   slice via atomic `fetch_add(1)` and then steals remaining indices from
//!   siblings in a coprime stride, eliminating straggler tails on skewed
//!   spatial batches.
//! - **`panic = "unwind"` safety:** panics in any worker (or the caller) are
//!   caught, abort remaining claims, still satisfy the completion barrier, and
//!   rethrow on the calling thread via `std::panic::resume_unwind`.

use std::any::Any;
use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Default intra-tick spin window before workers fall back to futex sleep.
pub const DEFAULT_SPIN_BUDGET: Duration = Duration::from_micros(40);

/// Opt-in `fleet-profile` per-worker timing slot (padded to 64 bytes, zero heap alloc).
#[cfg(feature = "fleet-profile")]
pub const MAX_PROFILED_WORKERS: usize = 16;

/// Calling thread's on-CPU nanoseconds (`CLOCK_THREAD_CPUTIME_ID` on Linux).
#[cfg(feature = "fleet-profile")]
#[inline]
pub fn thread_cpu_ns() -> u64 {
    beichen_profiler::thread_cpu_ns()
}

/// Snapshot of one participant's timings in the most recent `ForkJoinPool` dispatch.
#[cfg(feature = "fleet-profile")]
#[derive(Clone, Copy, Debug, Default)]
pub struct WorkerDispatchStats {
    pub wake_delay_ns: u64,
    pub exec_wall_ns: u64,
    pub exec_cpu_ns: u64,
    pub items_claimed: u64,
}

/// Snapshot of the most recent `ForkJoinPool::dispatch_raw` call.
#[cfg(feature = "fleet-profile")]
#[derive(Clone, Copy, Debug, Default)]
pub struct LastDispatchStats {
    pub num_threads: usize,
    pub total_items: usize,
    pub dispatch_wall_ns: u64,
    pub join_wait_wall_ns: u64,
    pub join_wait_cpu_ns: u64,
    pub notified_sleepers: bool,
    pub workers: [WorkerDispatchStats; MAX_PROFILED_WORKERS],
}

#[cfg(feature = "fleet-profile")]
#[repr(align(64))]
struct WorkerTimingSlot {
    wake_delay_ns: AtomicU64,
    exec_wall_ns: AtomicU64,
    exec_cpu_ns: AtomicU64,
    items_claimed: AtomicU64,
}

#[cfg(feature = "fleet-profile")]
impl WorkerTimingSlot {
    const fn new() -> Self {
        Self {
            wake_delay_ns: AtomicU64::new(0),
            exec_wall_ns: AtomicU64::new(0),
            exec_cpu_ns: AtomicU64::new(0),
            items_claimed: AtomicU64::new(0),
        }
    }

    #[inline]
    fn reset(&self) {
        self.wake_delay_ns.store(0, Ordering::Relaxed);
        self.exec_wall_ns.store(0, Ordering::Relaxed);
        self.exec_cpu_ns.store(0, Ordering::Relaxed);
        self.items_claimed.store(0, Ordering::Relaxed);
    }
}

#[cfg(feature = "fleet-profile")]
struct DispatchProfile {
    dispatch_t0: UnsafeCell<Option<Instant>>,
    total_items: AtomicUsize,
    dispatch_wall_ns: AtomicU64,
    join_wait_wall_ns: AtomicU64,
    join_wait_cpu_ns: AtomicU64,
    notified_sleepers: AtomicBool,
    workers: [WorkerTimingSlot; MAX_PROFILED_WORKERS],
}

#[cfg(feature = "fleet-profile")]
impl DispatchProfile {
    fn new() -> Self {
        Self {
            dispatch_t0: UnsafeCell::new(None),
            total_items: AtomicUsize::new(0),
            dispatch_wall_ns: AtomicU64::new(0),
            join_wait_wall_ns: AtomicU64::new(0),
            join_wait_cpu_ns: AtomicU64::new(0),
            notified_sleepers: AtomicBool::new(false),
            workers: [const { WorkerTimingSlot::new() }; MAX_PROFILED_WORKERS],
        }
    }
}

/// Cache-line padded wrapper preventing false sharing between hot atomics.
#[repr(align(64))]
struct CachePadded<T>(T);

/// Per-participant work range `[next, end)` padded to its own 64-byte cache line.
#[repr(align(64))]
struct WorkerRange {
    next: AtomicUsize,
    end: AtomicUsize,
}

impl WorkerRange {
    fn new() -> Self {
        Self {
            next: AtomicUsize::new(0),
            end: AtomicUsize::new(0),
        }
    }

    #[inline]
    fn set(&self, start: usize, end: usize) {
        self.next.store(start, Ordering::Relaxed);
        self.end.store(end, Ordering::Relaxed);
    }

    /// Lock-free single-item claim. Fast-checks `next >= end` with a plain load
    /// before issuing an RMW so exhausted ranges never dirty remote caches.
    #[inline]
    fn claim_one(&self) -> Option<usize> {
        let end = self.end.load(Ordering::Relaxed);
        if self.next.load(Ordering::Relaxed) >= end {
            return None;
        }
        let idx = self.next.fetch_add(1, Ordering::Relaxed);
        if idx < end {
            Some(idx)
        } else {
            None
        }
    }
}

/// Type-erased job descriptor stored in `PoolInner::job` while a dispatch runs.
///
/// Safety invariant: written exclusively by the caller holding `dispatch_lock`
/// before bumping `generation` (`SeqCst`), read exclusively by workers after
/// observing the bumped `generation` (`Acquire`), and never accessed after the
/// worker decrements `remaining_workers` (`Release`).
#[derive(Clone, Copy)]
struct JobSpec {
    /// Entrypoint invoked once per participant: `(ctx, worker_id)`.
    run_worker: unsafe fn(*const (), usize),
    ctx: *const (),
}

impl Default for JobSpec {
    fn default() -> Self {
        unsafe fn noop(_: *const (), _: usize) {}
        Self {
            run_worker: noop,
            ctx: std::ptr::null(),
        }
    }
}

struct SleepState {
    generation: u64,
    shutdown: bool,
}

struct PoolInner {
    num_threads: usize,
    steal_stride: usize,
    spin_budget: Duration,

    /// Serializes concurrent callers if an `Arc<ForkJoinPool>` is shared.
    /// Uncontended on the tick thread (~5 ns).
    dispatch_lock: Mutex<()>,

    /// Monotonically increasing dispatch counter (`SeqCst` at publish/sleep edge).
    generation: CachePadded<AtomicU64>,
    /// Number of background workers (`num_threads - 1`) still executing the
    /// active dispatch. Caller waits until this reaches `0`.
    remaining_workers: CachePadded<AtomicUsize>,
    /// Set by the caller when it transitions from brief spin to futex sleep on
    /// `done_cv` (forms the Dekker pair with `remaining_workers`).
    caller_waiting: CachePadded<AtomicBool>,
    /// Number of background workers currently committed to sleeping on
    /// `sleep_cv` (forms the Dekker pair with `generation`).
    sleeping_workers: CachePadded<AtomicUsize>,
    /// Hint set by [`ForkJoinPool::park_until_next_tick`] to skip the spin
    /// window and enter futex sleep immediately at tick end.
    park_signal: CachePadded<AtomicBool>,
    /// Set if any participant panics during the active dispatch so siblings
    /// stop claiming new indices promptly.
    aborted: CachePadded<AtomicBool>,
    /// Set by `Drop` to terminate all background workers cleanly.
    shutdown: CachePadded<AtomicBool>,

    /// Per-participant work ranges (`len == num_threads`).
    ranges: Box<[WorkerRange]>,

    /// Active type-erased job descriptor (see [`JobSpec`] safety invariant).
    job: UnsafeCell<JobSpec>,

    /// First panic payload caught during the active dispatch.
    panic_payload: Mutex<Option<Box<dyn Any + Send>>>,

    /// Futex sleep queue for workers whose spin budget elapsed or that were
    /// explicitly parked at end of tick.
    sleep_lock: Mutex<SleepState>,
    sleep_cv: Condvar,

    /// Futex sleep queue for the calling thread when a background worker is
    /// delayed (e.g., preempted or waking from futex under CPU contention).
    done_lock: Mutex<()>,
    done_cv: Condvar,

    #[cfg(feature = "fleet-profile")]
    profile: DispatchProfile,
}

// SAFETY: `PoolInner` synchronizes every non-atomic field (`job`) through
// `dispatch_lock` + `generation` (`SeqCst`/`Acquire`) + `remaining_workers`
// (`Release`/`Acquire`). All other fields are `Sync`.
unsafe impl Sync for PoolInner {}
unsafe impl Send for PoolInner {}

impl PoolInner {
    fn record_panic(&self, payload: Box<dyn Any + Send>) {
        self.aborted.0.store(true, Ordering::Relaxed);
        let mut slot = self.panic_payload.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(payload);
        }
    }

    /// Drain participant `worker_id`'s own range and then steal from siblings
    /// in coprime-stride order until all ranges are exhausted or aborted.
    #[inline]
    fn drain_indices(&self, worker_id: usize, mut f: impl FnMut(usize)) {
        let n = self.num_threads;
        // 1) Own contiguous range first (hot local cache line). Claim one
        //    coarse item at a time so a stalled or preempted worker never locks
        //    multiple spatial batches (e.g. up to 4 × 64 entities/chunks)
        //    unstealably from idle siblings.
        let own = &self.ranges[worker_id];
        while let Some(idx) = own.claim_one() {
            if self.aborted.0.load(Ordering::Relaxed) {
                return;
            }
            #[cfg(feature = "fleet-profile")]
            if worker_id < MAX_PROFILED_WORKERS {
                self.profile.workers[worker_id].items_claimed.fetch_add(1, Ordering::Relaxed);
            }
            f(idx);
        }
        if n <= 1 {
            return;
        }
        // 2) Steal one item at a time from siblings in coprime order until a
        //    full sweep finds no work, keeping remaining tail items stealable
        //    by every idle sibling.
        let stride = self.steal_stride;
        loop {
            let mut stole_any = false;
            let mut victim = worker_id;
            for _ in 1..n {
                victim = (victim + stride) % n;
                let range = &self.ranges[victim];
                while let Some(idx) = range.claim_one() {
                    stole_any = true;
                    if self.aborted.0.load(Ordering::Relaxed) {
                        return;
                    }
                    #[cfg(feature = "fleet-profile")]
                    if worker_id < MAX_PROFILED_WORKERS {
                        self.profile.workers[worker_id]
                            .items_claimed
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    f(idx);
                }
            }
            if !stole_any {
                return;
            }
        }
    }

    fn worker_loop(self: Arc<Self>, worker_id: usize) {
        let mut seen_gen = 0u64;
        loop {
            // 1) Spin phase: zero syscalls between intra-tick phases.
            let mut next_gen = self.generation.0.load(Ordering::Acquire);
            if next_gen == seen_gen {
                let spin_start = Instant::now();
                let mut spins: u32 = 0;
                loop {
                    next_gen = self.generation.0.load(Ordering::Acquire);
                    if next_gen != seen_gen {
                        break;
                    }
                    if self.shutdown.0.load(Ordering::Acquire) {
                        return;
                    }
                    if self.park_signal.0.load(Ordering::Relaxed) {
                        break;
                    }
                    spins = spins.wrapping_add(1);
                    if (spins & 0xFF) == 0 && spin_start.elapsed() >= self.spin_budget {
                        break;
                    }
                    core::hint::spin_loop();
                }
            }

            // 2) Futex sleep phase (Dekker fence with `generation`).
            if next_gen == seen_gen {
                self.sleeping_workers.0.fetch_add(1, Ordering::SeqCst);
                next_gen = self.generation.0.load(Ordering::SeqCst);
                if next_gen == seen_gen {
                    if self.shutdown.0.load(Ordering::SeqCst) {
                        self.sleeping_workers.0.fetch_sub(1, Ordering::SeqCst);
                        return;
                    }
                    let mut st = self.sleep_lock.lock().unwrap_or_else(|e| e.into_inner());
                    while !st.shutdown && self.generation.0.load(Ordering::Acquire) == seen_gen {
                        st = self.sleep_cv.wait(st).unwrap_or_else(|e| e.into_inner());
                    }
                    let shutting_down = st.shutdown;
                    drop(st);
                    self.sleeping_workers.0.fetch_sub(1, Ordering::SeqCst);
                    if shutting_down && self.generation.0.load(Ordering::Acquire) == seen_gen {
                        return;
                    }
                    next_gen = self.generation.0.load(Ordering::Acquire);
                    if next_gen == seen_gen {
                        continue;
                    }
                } else {
                    self.sleeping_workers.0.fetch_sub(1, Ordering::SeqCst);
                }
            }

            seen_gen = next_gen;

            // 3) Execute active dispatch with unwind-safe barrier decrement.
            struct FinishGuard<'a>(&'a PoolInner);
            impl Drop for FinishGuard<'_> {
                #[inline]
                fn drop(&mut self) {
                    // `SeqCst` pairs with the caller's `caller_waiting` Dekker
                    // fence so the last worker never misses a sleeping caller
                    // and uncontended fast paths take zero locks.
                    if self.0.remaining_workers.0.fetch_sub(1, Ordering::SeqCst) == 1
                        && self.0.caller_waiting.0.load(Ordering::SeqCst)
                    {
                        let _guard = self.0.done_lock.lock().unwrap_or_else(|e| e.into_inner());
                        self.0.done_cv.notify_one();
                    }
                }
            }
            let _guard = FinishGuard(&self);

            // SAFETY: `generation` Acquire-load synchronized with caller's
            // `SeqCst` publish after writing `*self.job.get()`.
            let job = unsafe { *self.job.get() };
            #[cfg(feature = "fleet-profile")]
            let (prof_t0, prof_c0) = {
                let now = Instant::now();
                if worker_id < MAX_PROFILED_WORKERS {
                    if let Some(d0) = unsafe { *self.profile.dispatch_t0.get() } {
                        self.profile.workers[worker_id]
                            .wake_delay_ns
                            .store(now.saturating_duration_since(d0).as_nanos() as u64, Ordering::Relaxed);
                    }
                }
                (now, thread_cpu_ns())
            };
            let res = panic::catch_unwind(AssertUnwindSafe(|| unsafe {
                (job.run_worker)(job.ctx, worker_id);
            }));
            #[cfg(feature = "fleet-profile")]
            if worker_id < MAX_PROFILED_WORKERS {
                let slot = &self.profile.workers[worker_id];
                slot.exec_wall_ns.store(prof_t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
                slot.exec_cpu_ns
                    .store(thread_cpu_ns().saturating_sub(prof_c0), Ordering::Relaxed);
            }
            if let Err(payload) = res {
                self.record_panic(payload);
            }
            // `_guard` drops here, signaling completion to the caller.
        }
    }

    fn dispatch_raw(&self, len: usize, run_worker: unsafe fn(*const (), usize), ctx: *const ()) {
        let _lock = self.dispatch_lock.lock().unwrap_or_else(|e| e.into_inner());
        let n = self.num_threads;

        // Partition `0..len` evenly across `n` participants.
        let base = len / n;
        let rem = len % n;
        let mut cursor = 0usize;
        for i in 0..n {
            let take = base + usize::from(i < rem);
            self.ranges[i].set(cursor, cursor + take);
            cursor += take;
        }
        debug_assert_eq!(cursor, len);

        self.aborted.0.store(false, Ordering::Relaxed);
        *self.panic_payload.lock().unwrap_or_else(|e| e.into_inner()) = None;

        // SAFETY: we hold `dispatch_lock` and all workers are idle (`remaining_workers == 0`).
        unsafe {
            *self.job.get() = JobSpec { run_worker, ctx };
        }

        let bg_workers = n - 1;
        self.remaining_workers.0.store(bg_workers, Ordering::Relaxed);
        self.park_signal.0.store(false, Ordering::Relaxed);

        #[cfg(feature = "fleet-profile")]
        let dispatch_t0 = {
            let now = Instant::now();
            // SAFETY: we hold `dispatch_lock` and all workers are idle (`remaining_workers == 0`).
            unsafe {
                *self.profile.dispatch_t0.get() = Some(now);
            }
            self.profile.total_items.store(len, Ordering::Relaxed);
            for i in 0..n.min(MAX_PROFILED_WORKERS) {
                self.profile.workers[i].reset();
            }
            now
        };

        // Publish job (`SeqCst` pairs with worker `sleeping_workers` Dekker fence).
        let next_gen = self.generation.0.fetch_add(1, Ordering::SeqCst) + 1;
        let woke_sleepers = bg_workers > 0 && self.sleeping_workers.0.load(Ordering::SeqCst) > 0;
        #[cfg(feature = "fleet-profile")]
        self.profile.notified_sleepers.store(woke_sleepers, Ordering::Relaxed);
        if woke_sleepers {
            let mut st = self.sleep_lock.lock().unwrap_or_else(|e| e.into_inner());
            st.generation = next_gen;
            drop(st);
            self.sleep_cv.notify_all();
        }

        // Participant 0 (the calling tick thread) executes immediately.
        #[cfg(feature = "fleet-profile")]
        let (p0_t0, p0_c0) = (Instant::now(), thread_cpu_ns());
        let res = panic::catch_unwind(AssertUnwindSafe(|| unsafe {
            run_worker(ctx, 0);
        }));
        #[cfg(feature = "fleet-profile")]
        {
            let slot = &self.profile.workers[0];
            slot.wake_delay_ns
                .store(p0_t0.saturating_duration_since(dispatch_t0).as_nanos() as u64, Ordering::Relaxed);
            slot.exec_wall_ns.store(p0_t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
            slot.exec_cpu_ns
                .store(thread_cpu_ns().saturating_sub(p0_c0), Ordering::Relaxed);
        }
        if let Err(payload) = res {
            self.record_panic(payload);
        }

        // Wait for all background workers to release `ctx` before returning.
        #[cfg(feature = "fleet-profile")]
        let (jw_t0, jw_c0) = (Instant::now(), thread_cpu_ns());
        self.wait_for_workers();
        #[cfg(feature = "fleet-profile")]
        {
            self.profile
                .join_wait_wall_ns
                .store(jw_t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
            self.profile
                .join_wait_cpu_ns
                .store(thread_cpu_ns().saturating_sub(jw_c0), Ordering::Relaxed);
            self.profile
                .dispatch_wall_ns
                .store(dispatch_t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }

        if let Some(payload) = self.panic_payload.lock().unwrap_or_else(|e| e.into_inner()).take() {
            panic::resume_unwind(payload);
        }
    }

    /// Wait for all background workers to finish the active dispatch.
    ///
    /// Fast path: spins briefly with `core::hint::spin_loop()` so uncontended
    /// microsecond dispatches complete with zero syscalls. If a worker is still
    /// running (e.g., delayed waking from futex under container/host CPU
    /// contention), yields briefly and then parks on `done_cv` so the tick
    /// thread never starves the worker it is waiting on.
    #[inline]
    fn wait_for_workers(&self) {
        if self.remaining_workers.0.load(Ordering::Acquire) == 0 {
            return;
        }
        for _ in 0..256 {
            core::hint::spin_loop();
            if self.remaining_workers.0.load(Ordering::Acquire) == 0 {
                return;
            }
        }
        for _ in 0..4 {
            std::thread::yield_now();
            if self.remaining_workers.0.load(Ordering::Acquire) == 0 {
                return;
            }
        }
        self.caller_waiting.0.store(true, Ordering::SeqCst);
        if self.remaining_workers.0.load(Ordering::SeqCst) != 0 {
            let mut guard = self.done_lock.lock().unwrap_or_else(|e| e.into_inner());
            while self.remaining_workers.0.load(Ordering::Acquire) != 0 {
                guard = self.done_cv.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
        }
        self.caller_waiting.0.store(false, Ordering::Relaxed);
    }
}

/// Persistent spin-then-futex fork-join worker pool.
pub struct ForkJoinPool {
    inner: Arc<PoolInner>,
    workers: Vec<JoinHandle<()>>,
}

impl ForkJoinPool {
    /// Spawn a pool with `num_threads` total participants (`1` calling thread
    /// plus `num_threads.saturating_sub(1)` background worker threads).
    pub fn new(num_threads: usize) -> std::io::Result<Self> {
        Self::with_spin_budget(num_threads, DEFAULT_SPIN_BUDGET)
    }

    /// Spawn a pool with an explicit intra-tick spin window before futex sleep.
    pub fn with_spin_budget(num_threads: usize, spin_budget: Duration) -> std::io::Result<Self> {
        let num_threads = num_threads.max(1);
        let steal_stride = pick_coprime_stride(num_threads);
        let ranges = (0..num_threads)
            .map(|_| WorkerRange::new())
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let inner = Arc::new(PoolInner {
            num_threads,
            steal_stride,
            spin_budget,
            dispatch_lock: Mutex::new(()),
            generation: CachePadded(AtomicU64::new(0)),
            remaining_workers: CachePadded(AtomicUsize::new(0)),
            caller_waiting: CachePadded(AtomicBool::new(false)),
            sleeping_workers: CachePadded(AtomicUsize::new(0)),
            park_signal: CachePadded(AtomicBool::new(false)),
            aborted: CachePadded(AtomicBool::new(false)),
            shutdown: CachePadded(AtomicBool::new(false)),
            ranges,
            job: UnsafeCell::new(JobSpec::default()),
            panic_payload: Mutex::new(None),
            sleep_lock: Mutex::new(SleepState {
                generation: 0,
                shutdown: false,
            }),
            sleep_cv: Condvar::new(),
            done_lock: Mutex::new(()),
            done_cv: Condvar::new(),
            #[cfg(feature = "fleet-profile")]
            profile: DispatchProfile::new(),
        });

        let mut workers = Vec::with_capacity(num_threads - 1);
        for worker_id in 1..num_threads {
            let shared = Arc::clone(&inner);
            let name = format!("beichen-t2-{worker_id}");
            match std::thread::Builder::new().name(name).spawn(move || {
                shared.worker_loop(worker_id);
            }) {
                Ok(handle) => workers.push(handle),
                Err(e) => {
                    // Cleanly tear down any workers already spawned before propagating error.
                    inner.shutdown.0.store(true, Ordering::SeqCst);
                    {
                        let mut st = inner.sleep_lock.lock().unwrap_or_else(|e| e.into_inner());
                        st.shutdown = true;
                    }
                    inner.sleep_cv.notify_all();
                    for h in workers {
                        let _ = h.join();
                    }
                    return Err(e);
                }
            }
        }

        Ok(Self { inner, workers })
    }

    /// Total number of participating threads (`1` caller + background workers).
    #[inline]
    pub fn num_threads(&self) -> usize {
        self.inner.num_threads
    }

    /// Snapshot per-worker and join-wait timings from the most recent dispatch.
    #[cfg(feature = "fleet-profile")]
    pub fn last_dispatch_stats(&self) -> LastDispatchStats {
        let p = &self.inner.profile;
        let n = self.inner.num_threads;
        let mut workers = [WorkerDispatchStats::default(); MAX_PROFILED_WORKERS];
        for (i, out) in workers.iter_mut().take(n.min(MAX_PROFILED_WORKERS)).enumerate() {
            let slot = &p.workers[i];
            *out = WorkerDispatchStats {
                wake_delay_ns: slot.wake_delay_ns.load(Ordering::Relaxed),
                exec_wall_ns: slot.exec_wall_ns.load(Ordering::Relaxed),
                exec_cpu_ns: slot.exec_cpu_ns.load(Ordering::Relaxed),
                items_claimed: slot.items_claimed.load(Ordering::Relaxed),
            };
        }
        LastDispatchStats {
            num_threads: n,
            total_items: p.total_items.load(Ordering::Relaxed),
            dispatch_wall_ns: p.dispatch_wall_ns.load(Ordering::Relaxed),
            join_wait_wall_ns: p.join_wait_wall_ns.load(Ordering::Relaxed),
            join_wait_cpu_ns: p.join_wait_cpu_ns.load(Ordering::Relaxed),
            notified_sleepers: p.notified_sleepers.load(Ordering::Relaxed),
            workers,
        }
    }

    /// Signal spinning workers to enter futex sleep immediately.
    ///
    /// Call once at the end of each server tick so workers consume ~0% CPU
    /// while the tick thread sleeps until the next 50 ms tick boundary.
    #[inline]
    pub fn park_until_next_tick(&self) {
        self.inner.park_signal.0.store(true, Ordering::Relaxed);
    }

    /// Run `f(idx)` for every `idx in 0..len` in parallel across the pool.
    #[inline]
    pub fn for_each_index<F>(&self, len: usize, f: F)
    where
        F: Fn(usize) + Sync,
    {
        if len == 0 {
            return;
        }
        if len == 1 || self.inner.num_threads <= 1 {
            for idx in 0..len {
                f(idx);
            }
            return;
        }
        struct Ctx<'a, F> {
            inner: &'a PoolInner,
            f: &'a F,
        }
        unsafe fn tramp<F: Fn(usize) + Sync>(ptr: *const (), worker_id: usize) {
            // SAFETY: `ptr` points to `Ctx<F>` on caller's stack for the duration of `dispatch_raw`.
            let ctx = unsafe { &*(ptr as *const Ctx<'_, F>) };
            ctx.inner.drain_indices(worker_id, |idx| (ctx.f)(idx));
        }
        let ctx = Ctx {
            inner: &self.inner,
            f: &f,
        };
        self.inner.dispatch_raw(len, tramp::<F>, (&ctx as *const Ctx<'_, F>).cast());
    }

    /// Run `work(&mut state, idx)` for every `idx in 0..len`, initializing one
    /// per-worker `state = init(worker_id)` once per participating thread.
    pub fn for_each_index_with_init<S, Init, Work>(&self, len: usize, init: Init, work: Work)
    where
        Init: Fn(usize) -> S + Sync,
        Work: Fn(&mut S, usize) + Sync,
    {
        if len == 0 {
            return;
        }
        if len == 1 || self.inner.num_threads <= 1 {
            let mut state = init(0);
            for idx in 0..len {
                work(&mut state, idx);
            }
            return;
        }
        struct Ctx<'a, Init, Work> {
            inner: &'a PoolInner,
            init: &'a Init,
            work: &'a Work,
        }
        unsafe fn tramp<S, Init, Work>(ptr: *const (), worker_id: usize)
        where
            Init: Fn(usize) -> S + Sync,
            Work: Fn(&mut S, usize) + Sync,
        {
            // SAFETY: `ptr` points to `Ctx` on caller's stack for the duration of `dispatch_raw`.
            let ctx = unsafe { &*(ptr as *const Ctx<'_, Init, Work>) };
            let mut state: Option<S> = None;
            ctx.inner.drain_indices(worker_id, |idx| {
                let s = state.get_or_insert_with(|| (ctx.init)(worker_id));
                (ctx.work)(s, idx);
            });
        }
        let ctx = Ctx {
            inner: &self.inner,
            init: &init,
            work: &work,
        };
        self.inner.dispatch_raw(
            len,
            tramp::<S, Init, Work>,
            (&ctx as *const Ctx<'_, Init, Work>).cast(),
        );
    }

    /// Evaluate `f(idx)` for every `idx in 0..len` in parallel and collect the
    /// results into a `Vec<T>` in exact ascending index order `0..len`.
    pub fn map_indexed<T, F>(&self, len: usize, f: F) -> Vec<T>
    where
        T: Send,
        F: Fn(usize) -> T + Sync,
    {
        if len == 0 {
            return Vec::new();
        }
        if len == 1 || self.inner.num_threads <= 1 {
            return (0..len).map(f).collect();
        }

        let mut out: Vec<MaybeUninit<T>> = Vec::with_capacity(len);
        // SAFETY: `MaybeUninit<T>` requires no initialization.
        unsafe { out.set_len(len) };
        let needs_drop = std::mem::needs_drop::<T>();
        // Only allocate init tracking when `T` actually has a destructor;
        // `Relaxed` stores suffice because `dispatch_raw`'s Release/Acquire
        // completion barrier synchronizes all writes before `Drop` can run.
        let init_flags: Vec<AtomicBool> = if needs_drop {
            (0..len).map(|_| AtomicBool::new(false)).collect()
        } else {
            Vec::new()
        };

        /// Ensures partially initialized slots are dropped (and uninitialized
        /// slots are never dropped) if any worker panics during `for_each_index`.
        struct PartialInitGuard<'a, T> {
            out: &'a mut [MaybeUninit<T>],
            init_flags: &'a [AtomicBool],
            armed: bool,
        }
        impl<T> Drop for PartialInitGuard<'_, T> {
            fn drop(&mut self) {
                if !self.armed || self.init_flags.is_empty() {
                    return;
                }
                for i in 0..self.out.len() {
                    if self.init_flags[i].load(Ordering::Relaxed) {
                        // SAFETY: slot `i` was initialized before setting `init_flags[i]`,
                        // and `dispatch_raw` synchronized all workers before unwinding.
                        unsafe { self.out[i].assume_init_drop() };
                    }
                }
            }
        }

        #[derive(Clone, Copy)]
        struct SendPtr<T>(*mut MaybeUninit<T>);
        impl<T> SendPtr<T> {
            #[inline]
            unsafe fn write_at(&self, idx: usize, val: T) {
                unsafe { self.0.add(idx).write(MaybeUninit::new(val)) };
            }
        }
        // SAFETY: each `idx in 0..len` is claimed by at most one thread (disjoint writes).
        unsafe impl<T: Send> Sync for SendPtr<T> {}
        unsafe impl<T: Send> Send for SendPtr<T> {}

        let ptr = SendPtr(out.as_mut_ptr());
        let mut guard = PartialInitGuard {
            out: &mut out,
            init_flags: &init_flags,
            armed: needs_drop,
        };

        self.for_each_index(len, |idx| {
            let val = f(idx);
            // SAFETY: `idx < len` and each `idx` is claimed uniquely by one participant.
            unsafe {
                ptr.write_at(idx, val);
            }
            if needs_drop {
                guard.init_flags[idx].store(true, Ordering::Relaxed);
            }
        });

        // All `len` elements completed without panic; disarm drop guard and convert.
        guard.armed = false;
        drop(guard);

        let cap = out.capacity();
        let raw = out.as_mut_ptr() as *mut T;
        std::mem::forget(out);
        // SAFETY: every slot `0..len` was written with a valid `T` and `MaybeUninit<T>` has identical layout to `T`.
        unsafe { Vec::from_raw_parts(raw, len, cap) }
    }

    /// Visit every element `(idx, &mut elem)` of `slice` in parallel.
    pub fn for_each_mut<T, F>(&self, slice: &mut [T], f: F)
    where
        T: Send,
        F: Fn(usize, &mut T) + Sync,
    {
        let len = slice.len();
        if len == 0 {
            return;
        }
        if len == 1 || self.inner.num_threads <= 1 {
            for (idx, item) in slice.iter_mut().enumerate() {
                f(idx, item);
            }
            return;
        }
        #[derive(Clone, Copy)]
        struct MutPtr<T>(*mut T);
        impl<T> MutPtr<T> {
            #[inline]
            #[allow(clippy::mut_from_ref)]
            unsafe fn get_mut(&self, idx: usize) -> &mut T {
                unsafe { &mut *self.0.add(idx) }
            }
        }
        // SAFETY: each `idx in 0..len` is claimed by at most one thread (disjoint `&mut T`).
        unsafe impl<T: Send> Sync for MutPtr<T> {}
        unsafe impl<T: Send> Send for MutPtr<T> {}

        let base = MutPtr(slice.as_mut_ptr());
        self.for_each_index(len, |idx| {
            // SAFETY: `idx < len` and no two threads ever claim the same `idx`.
            let elem = unsafe { base.get_mut(idx) };
            f(idx, elem);
        });
    }

    /// Visit disjoint mutable chunks of `slice` (each up to `chunk_size` elements)
    /// in parallel, with one per-worker state initialized via `init(worker_id)`.
    pub fn for_each_chunk_mut_with_init<T, S, Init, Work>(
        &self,
        slice: &mut [T],
        chunk_size: usize,
        init: Init,
        work: Work,
    ) where
        T: Send,
        Init: Fn(usize) -> S + Sync,
        Work: Fn(&mut S, usize, &mut [T]) + Sync,
    {
        let len = slice.len();
        if len == 0 {
            return;
        }
        let chunk_size = chunk_size.max(1);
        let num_chunks = len.div_ceil(chunk_size);
        if num_chunks == 1 || self.inner.num_threads <= 1 {
            let mut state = init(0);
            for (ci, chunk) in slice.chunks_mut(chunk_size).enumerate() {
                work(&mut state, ci, chunk);
            }
            return;
        }
        #[derive(Clone, Copy)]
        struct SlicePtr<T> {
            ptr: *mut T,
            len: usize,
        }
        impl<T> SlicePtr<T> {
            #[inline]
            #[allow(clippy::mut_from_ref)]
            unsafe fn chunk_mut(&self, start: usize, chunk_size: usize) -> &mut [T] {
                let count = (self.len - start).min(chunk_size);
                unsafe { std::slice::from_raw_parts_mut(self.ptr.add(start), count) }
            }
        }
        // SAFETY: disjoint chunk ranges `[start, end)` are claimed uniquely per `chunk_idx`.
        unsafe impl<T: Send> Sync for SlicePtr<T> {}
        unsafe impl<T: Send> Send for SlicePtr<T> {}

        let sp = SlicePtr {
            ptr: slice.as_mut_ptr(),
            len,
        };
        self.for_each_index_with_init(num_chunks, init, |state, ci| {
            let start = ci * chunk_size;
            // SAFETY: `[start, start + count)` is within `0..sp.len` and disjoint across `ci`.
            let chunk = unsafe { sp.chunk_mut(start, chunk_size) };
            work(state, ci, chunk);
        });
    }
}

impl Drop for ForkJoinPool {
    fn drop(&mut self) {
        self.inner.shutdown.0.store(true, Ordering::SeqCst);
        {
            let mut st = self.inner.sleep_lock.lock().unwrap_or_else(|e| e.into_inner());
            st.shutdown = true;
        }
        self.inner.sleep_cv.notify_all();
        for h in self.workers.drain(..) {
            let _ = h.join();
        }
    }
}

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

/// Choose a coprime victim-stealing stride so every worker visits all siblings
/// in a distinct order and minimizes synchronized contention on the same victim.
fn pick_coprime_stride(n: usize) -> usize {
    if n <= 2 {
        return 1;
    }
    let mut cand = (n / 2) | 1;
    while cand < n {
        if gcd(cand, n) == 1 {
            return cand;
        }
        cand += 2;
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn for_each_index_covers_every_item_exactly_once() {
        for threads in [1, 2, 4, 8] {
            let pool = ForkJoinPool::new(threads).expect("build pool");
            assert_eq!(pool.num_threads(), threads);
            for len in [0, 1, 2, 3, 7, 64, 1025] {
                let hits: Vec<AtomicUsize> = (0..len).map(|_| AtomicUsize::new(0)).collect();
                pool.for_each_index(len, |i| {
                    hits[i].fetch_add(1, Ordering::Relaxed);
                });
                for (i, h) in hits.iter().enumerate() {
                    assert_eq!(h.load(Ordering::Relaxed), 1, "threads={threads} len={len} i={i}");
                }
            }
        }
    }

    #[test]
    fn map_indexed_preserves_exact_order_and_for_each_mut_updates_disjoint_slots() {
        let pool = ForkJoinPool::new(4).expect("build pool");
        let mapped: Vec<usize> = pool.map_indexed(500, |i| i * 3 + 7);
        let expected: Vec<usize> = (0..500).map(|i| i * 3 + 7).collect();
        assert_eq!(mapped, expected);

        let mut data: Vec<u64> = (0..500).collect();
        pool.for_each_mut(&mut data, |idx, v| {
            *v = (*v).wrapping_mul(2).wrapping_add(idx as u64);
        });
        for (i, &v) in data.iter().enumerate() {
            assert_eq!(v, (i as u64) * 3);
        }
    }

    #[test]
    fn coprime_work_stealing_drains_skewed_workloads() {
        let pool = ForkJoinPool::new(4).expect("build pool");
        let completed = AtomicUsize::new(0);
        pool.for_each_index(64, |i| {
            if i == 0 {
                // Slow straggler on worker 0; siblings must steal the remaining work.
                std::thread::sleep(Duration::from_millis(8));
            }
            completed.fetch_add(1, Ordering::Relaxed);
        });
        assert_eq!(completed.load(Ordering::Relaxed), 64);
    }

    #[test]
    fn park_until_next_tick_and_rapid_futex_wakeups_never_deadlock() {
        let pool = ForkJoinPool::with_spin_budget(4, Duration::from_micros(20)).expect("build pool");
        for round in 0..120usize {
            let sum = AtomicUsize::new(0);
            pool.for_each_index(32, |i| {
                sum.fetch_add(i + 1, Ordering::Relaxed);
            });
            assert_eq!(sum.load(Ordering::Relaxed), 32 * 33 / 2);
            if round % 2 == 0 {
                pool.park_until_next_tick();
                // Allow workers to actually enter futex sleep on some iterations.
                if round % 10 == 0 {
                    std::thread::sleep(Duration::from_micros(200));
                }
            }
        }
    }

    #[test]
    fn panic_in_worker_propagates_drops_partial_outputs_and_keeps_pool_healthy() {
        let pool = ForkJoinPool::new(4).expect("build pool");
        let live_drops = Arc::new(AtomicUsize::new(0));
        struct DropCounter(Arc<AtomicUsize>);
        impl Drop for DropCounter {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
        let created = Arc::new(AtomicUsize::new(0));
        let c_ref = &created;
        let d_ref = &live_drops;

        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            let _: Vec<DropCounter> = pool.map_indexed(64, |i| {
                if i == 37 {
                    panic!("deliberate worker panic at {i}");
                }
                c_ref.fetch_add(1, Ordering::Relaxed);
                DropCounter(Arc::clone(d_ref))
            });
        }));
        assert!(res.is_err(), "worker panic must propagate to caller");
        assert_eq!(
            created.load(Ordering::Relaxed),
            live_drops.load(Ordering::Relaxed),
            "every initialized DropCounter must be dropped on unwind (zero leaks, zero uninit drops)"
        );

        // Pool must remain completely usable after a caught panic.
        let ok = pool.map_indexed(16, |i| i + 10);
        assert_eq!(ok, (10..26).collect::<Vec<_>>());
    }

    #[test]
    fn for_each_chunk_mut_with_init_initializes_per_worker_state() {
        let pool = ForkJoinPool::new(4).expect("build pool");
        let mut items: Vec<u32> = (0..1000).collect();
        let inits = AtomicUsize::new(0);
        pool.for_each_chunk_mut_with_init(
            &mut items,
            32,
            |_wid| {
                inits.fetch_add(1, Ordering::Relaxed);
                10u32
            },
            |bias, _ci, chunk| {
                for x in chunk {
                    *x += *bias;
                }
            },
        );
        assert!(inits.load(Ordering::Relaxed) >= 1 && inits.load(Ordering::Relaxed) <= 4);
        for (i, &v) in items.iter().enumerate() {
            assert_eq!(v, i as u32 + 10);
        }
    }

    #[test]
    fn delayed_background_worker_wakes_parked_caller_cleanly() {
        let pool = ForkJoinPool::with_spin_budget(4, Duration::from_micros(10)).expect("build pool");
        for round in 0..8 {
            pool.park_until_next_tick();
            std::thread::sleep(Duration::from_micros(200));
            let completed = AtomicUsize::new(0);
            pool.for_each_index(16, |i| {
                // Force a background worker (range 1..3) to outlive the caller's
                // spin window so the caller exercises the `done_cv` futex path.
                if i == 15 {
                    std::thread::sleep(Duration::from_millis(5));
                }
                completed.fetch_add(1, Ordering::Relaxed);
            });
            assert_eq!(completed.load(Ordering::Relaxed), 16, "round {round}");
        }
    }

    #[test]
    fn single_item_claiming_allows_immediate_stealing_of_remaining_items() {
        let pool = ForkJoinPool::new(4).expect("build pool");
        let completed_others = AtomicUsize::new(0);
        // With 64 items across 4 threads (16 each), worker 0 starts on item 0.
        // Under single-item claiming, items 1..64 (including 1, 2, 3 in worker
        // 0's own partition) must all be stolen and completed by siblings while
        // worker 0 waits on item 0.
        pool.for_each_index(64, |i| {
            if i == 0 {
                let deadline = Instant::now() + Duration::from_secs(2);
                while completed_others.load(Ordering::Acquire) < 63 && Instant::now() < deadline {
                    std::thread::yield_now();
                }
                assert_eq!(
                    completed_others.load(Ordering::Acquire),
                    63,
                    "siblings must steal all 63 remaining items including 1..4"
                );
            } else {
                completed_others.fetch_add(1, Ordering::Release);
            }
        });
    }

    #[test]
    fn caller_barrier_parks_and_wakes_promptly_when_worker_delayed() {
        let pool = ForkJoinPool::with_spin_budget(2, Duration::from_micros(20)).expect("build pool");
        for round in 0..8usize {
            let done = AtomicUsize::new(0);
            pool.for_each_index(2, |idx| {
                if idx == 1 {
                    std::thread::sleep(Duration::from_millis(3));
                }
                done.fetch_add(1, Ordering::Relaxed);
            });
            assert_eq!(done.load(Ordering::Relaxed), 2, "round {round}");
        }
    }
}
