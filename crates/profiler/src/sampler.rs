//! Linux x86_64/aarch64 wall-clock sampler.
//!
//! Every thread that wants to be sampled calls [`register_current_thread`]
//! once: only the tid, the stack bounds (via `pthread_getattr_np`) and the
//! name land in a fixed table of 64 slots (only the small name is allocated).
//! [`Session::start`] allocates the sample ring of exactly
//! the threads it selects, publishes each ring through the slot's atomic
//! pointer *before* the timer starts, and installs a `SIGPROF` handler
//! (`SA_SIGINFO | SA_RESTART`). It then spawns two threads:
//!
//! - a timer that every `interval_us` sends `SIGPROF` to each selected thread
//!   with `tgkill` (wall-clock sampling, so blocked time shows), and
//! - a collector that drains the rings every 100 ms into per-thread stack
//!   counts and the sample lists of the 32 longest ticks.
//!
//! The handler reads pc/fp/sp out of the `ucontext` (`REG_RIP`/`REG_RBP`/
//! `REG_RSP` in `uc_mcontext.gregs` on x86_64; `pc`, `regs[29]`, `sp` on
//! aarch64), walks at most 128 frame pointers through kernel-copied 4 KiB
//! stack windows (invalid/unmapped frames stop the walk), and writes
//! `{tid, tags, n, pcs}` into that thread's published ring; return addresses
//! are stored one byte earlier so they name the call site. A slot whose
//! ring is not published yet (or was already unpublished) drops the sample.
//! Overflow increments a `dropped` counter. There is no allocation, lock or
//! formatted output or TLS access in the handler. The tag function may only
//! load atomics; Linux syscalls use raw ABI wrappers without libc/errno.
//!
//! Stopping a session first flips `ACTIVE`/the selection off, then joins
//! the timer thread, waits for every handler still in flight to leave
//! ([`HANDLERS_INFLIGHT`], a sequentially consistent entry counter), drains once more and
//! only then unpublishes and frees the rings. `tick_finished` records each
//! tick's wall time; the collector attaches it to the tick's pending
//! samples. With `only_ticks_over_ms` samples of a tick are kept only if
//! the tick was at least that long (the option forces [`ThreadFilter::Tick`]).

use std::cell::UnsafeCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, Once};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::report::{Profile, SampleSet, SlowTick, ThreadProfile, aggregate};
use crate::symbolize::Symbolizer;

/// Registered-thread table size.
const SLOTS: usize = 64;
/// The collector drains every 100 ms. At the default 4 ms interval these
/// retain 16 s of tick samples and 4 s per worker, including drain jitter.
/// RawSample is 1,064 bytes on our 64-bit targets: 4.16 MiB for the tick
/// ring and 1.04 MiB per worker (at most ~70 MiB for all 64 slots).
/// Very small custom intervals can overflow; dropped_samples reports that loss.
const RING_CAP: usize = 4_096;
const RING_CAP_WORKER: usize = 1_024;
/// Longest ticks the collector keeps stacks for.
const TOP_TICKS: usize = 32;
/// Finished ticks remembered for late-arriving samples.
const FINISHED_CAP: usize = 4_096;
/// Unfinished ticks kept at once before the oldest are folded into the tree.
const PENDING_CAP: usize = 4_096;
/// Collector drain period.
const DRAIN_EVERY: Duration = Duration::from_millis(100);

// ---------------------------------------------------------------------------
// Tags
// ---------------------------------------------------------------------------

/// Per-sample annotation produced by the caller-supplied tag fn.
///
/// `f` runs inside the signal handler: it may only load atomics.
#[derive(Clone, Copy, Debug, Default)]
pub struct Tags {
    /// Tick number the sample belongs to.
    pub tick: u64,
    /// Tick-phase id (index into the server's phase table).
    pub phase: u8,
    /// Kind of work the phase is doing (plugin-defined).
    pub work_kind: u8,
    /// Work identifier (entity id, plugin id, …).
    pub work_id: u64,
}

static TAG_FN: AtomicUsize = AtomicUsize::new(0);

/// Install the function the signal handler calls for each sample's [`Tags`].
/// `f` may only load atomics.
pub fn set_tag_fn(f: fn() -> Tags) {
    TAG_FN.store(f as usize, Ordering::Release);
}

// ---------------------------------------------------------------------------
// Thread registry
// ---------------------------------------------------------------------------

/// One sample: up to `max_frames` PCs (callee-first) plus the tag snapshot.
/// `pcs[0]` is the sampled program counter; every later entry is a return
/// address with the one-byte adjustment already applied, so all of them name
/// executed instructions — the symbolizer wants call sites, not the
/// instruction after a call.
#[derive(Clone, Copy)]
struct RawSample {
    tid: u64,
    tags: Tags,
    n: u32,
    truncated: bool,
    pcs: [u64; MAX_FRAMES],
}

const MAX_FRAMES: usize = 128;

impl RawSample {
    const ZERO: RawSample = RawSample {
        tid: 0,
        tags: Tags {
            tick: 0,
            phase: 0,
            work_kind: 0,
            work_id: 0,
        },
        n: 0,
        truncated: false,
        pcs: [0; MAX_FRAMES],
    };
}

/// Single-producer (the signal handler) single-consumer (the collector)
/// ring. The capacity check (`tail - head < cap`) keeps producer and
/// consumer on disjoint cells, so a plain array of `UnsafeCell` stays
/// data-race free. `cap` is a runtime value because the tick thread gets
/// [`RING_CAP`] and every other selected thread [`RING_CAP_WORKER`].
struct Ring {
    head: AtomicU64,
    tail: AtomicU64,
    dropped: AtomicU64,
    cap: u64,
    data: Box<[UnsafeCell<RawSample>]>,
    /// Pre-allocated 4 KiB window for `process_vm_readv` stack copies so the
    /// signal handler never places a 4 KiB buffer on the interrupted thread's
    /// stack. Exclusively accessed by the single signal handler owning this ring.
    scratch: UnsafeCell<Box<[u64; 512]>>,
}

impl Ring {
    fn new(cap: usize) -> Ring {
        // Vec→Box<[T]> allocates straight on the heap: never touch the stack
        // with a megabyte-sized array.
        let mut v = Vec::with_capacity(cap);
        v.resize_with(cap, || UnsafeCell::new(RawSample::ZERO));
        Ring {
            head: AtomicU64::new(0),
            tail: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            cap: cap as u64,
            data: v.into_boxed_slice(),
            scratch: UnsafeCell::new(Box::new([0u64; 512])),
        }
    }

    /// Signal-handler side: never locks, never allocates.
    fn push(&self, s: RawSample) {
        let head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Relaxed);
        if tail.wrapping_sub(head) >= self.cap {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        // SAFETY: `tail - head < cap` means the cell is not being read by
        // the single consumer, and this thread is the only producer.
        unsafe {
            *self.data[(tail % self.cap) as usize].get() = s;
        }
        self.tail.store(tail + 1, Ordering::Release);
    }

    /// Collector side: returns samples until the ring is empty.
    fn drain(&self, f: &mut impl FnMut(RawSample)) {
        loop {
            let head = self.head.load(Ordering::Relaxed);
            let tail = self.tail.load(Ordering::Acquire);
            if head == tail {
                return;
            }
            // SAFETY: `head < tail` means the cell holds a published sample;
            // the consumer is the only reader and the producer cannot wrap
            // into it before `head` advances.
            let s = unsafe { *self.data[(head % self.cap) as usize].get() };
            self.head.store(head + 1, Ordering::Release);
            f(s);
        }
    }
}

/// A registered thread.
struct Slot {
    /// 0 = free.
    tid: AtomicU64,
    name: Mutex<String>,
    /// Stack bounds [lo, hi).
    stack: [AtomicU64; 2],
    /// Published ring pointer. `Session::start` stores the ring here before
    /// the timer starts; the handler acquire-loads it and pushes only when
    /// non-null, so publishing/unpublishing is the session↔handler
    /// handshake. Stopped only after the handler can no longer be running.
    ring_ptr: AtomicUsize,
}

static SLOTS_TABLE: [Slot; SLOTS] = {
    const ZERO: Slot = Slot {
        tid: AtomicU64::new(0),
        name: Mutex::new(String::new()),
        stack: [AtomicU64::new(0), AtomicU64::new(0)],
        ring_ptr: AtomicUsize::new(0),
    };
    [ZERO; SLOTS]
};

/// Kernel tid of the current thread, without libc/TLS.
pub fn current_tid() -> u64 {
    raw_syscall(libc::SYS_gettid, [0; 6]) as u64
}

/// Linux ABI only: no libc wrapper, errno/TLS, allocation or user-space lock.
fn raw_syscall(number: libc::c_long, args: [usize; 6]) -> isize {
    let result: isize;
    // SAFETY: callers supply valid syscall arguments; registers and clobbers
    // follow the Linux x86_64/aarch64 syscall ABIs. The kernel validates reads.
    unsafe {
        #[cfg(target_arch = "x86_64")]
        std::arch::asm!("syscall",
            inlateout("rax") number as isize => result,
            in("rdi") args[0], in("rsi") args[1], in("rdx") args[2],
            in("r10") args[3], in("r8") args[4], in("r9") args[5],
            lateout("rcx") _, lateout("r11") _, options(nostack));
        #[cfg(target_arch = "aarch64")]
        std::arch::asm!("svc 0",
            in("x8") number, inlateout("x0") args[0] as isize => result,
            in("x1") args[1], in("x2") args[2], in("x3") args[3],
            in("x4") args[4], in("x5") args[5], options(nostack));
    }
    result
}

/// Stack words the handler walks via `process_vm_readv` only: every read is
/// kernel-validated into a pre-allocated 4 KiB window so an invalid frame
/// pointer returns an error instead of segfaulting the server. Direct in-place
/// pointer dereferences are never used.
struct StackReader<'a> {
    words: &'a mut [u64; 512],
    base: u64,
    bytes: usize,
    pid: i32,
}

impl StackReader<'_> {
    fn frame(&mut self, fp: u64, hi: u64) -> Option<(u64, u64)> {
        let end = fp.checked_add(16)?;
        if end > hi || fp & 7 != 0 {
            return None;
        }
        if fp < self.base || end > self.base.saturating_add(self.bytes as u64) {
            let len = (hi - fp).min(std::mem::size_of::<[u64; 512]>() as u64) as usize;
            let local = libc::iovec { iov_base: self.words.as_mut_ptr().cast(), iov_len: len };
            let remote = libc::iovec { iov_base: fp as *mut libc::c_void, iov_len: len };
            let n = raw_syscall(libc::SYS_process_vm_readv, [
                self.pid as usize, &local as *const _ as usize, 1,
                &remote as *const _ as usize, 1, 0,
            ]);
            if n < 16 {
                return None;
            }
            self.base = fp;
            self.bytes = n as usize;
        }
        let offset = ((fp - self.base) / 8) as usize;
        Some((self.words[offset], self.words[offset + 1]))
    }
}

fn stack_bounds() -> (u64, u64) {
    // SAFETY: pthread_getattr_np/attr_getstack/attr_destroy on the calling
    // thread's own pthread handle is always valid.
    unsafe {
        let mut attr: libc::pthread_attr_t = std::mem::zeroed();
        if libc::pthread_getattr_np(libc::pthread_self(), &mut attr) != 0 {
            return (0, 0);
        }
        let mut addr: *mut libc::c_void = std::ptr::null_mut();
        let mut size: libc::size_t = 0;
        let rc = libc::pthread_attr_getstack(&attr, &mut addr, &mut size);
        libc::pthread_attr_destroy(&mut attr);
        if rc != 0 || addr.is_null() {
            return (0, 0);
        }
        (addr as u64, addr as u64 + size as u64)
    }
}

/// Rings handed out to live sessions. Only compiled under `debug_assertions`
/// (tests); `debug_rings_live` exposes it.
#[cfg(debug_assertions)]
static DEBUG_RINGS_LIVE: AtomicU64 = AtomicU64::new(0);

/// Test-only view of [`DEBUG_RINGS_LIVE`]: rings handed to live sessions.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn debug_rings_live() -> u64 {
    DEBUG_RINGS_LIVE.load(Ordering::Relaxed)
}

/// Zeroes the stack bounds of its thread's slot when the thread exits, so the
/// signal handler never trusts bounds that describe a stack that no longer
/// exists: the kernel reuses a tid after its thread is gone, and a new
/// (unregistered) thread that inherited the tid would otherwise be walked
/// against the dead thread's range, reading memory that may be unmapped for it
/// (a fault in the handler). The handler treats `0` bounds as "not sampleable".
/// Runs from the thread's TLS destructors, before the tid can be recycled; the
/// slot itself stays claimed until `registered()` prunes it, which keeps the
/// slot index stable for a session that already selected it.
struct ExitGuard(u64);

impl Drop for ExitGuard {
    fn drop(&mut self) {
        for slot in SLOTS_TABLE.iter() {
            if slot.tid.load(Ordering::Acquire) == self.0 {
                slot.stack[0].store(0, Ordering::Release);
                slot.stack[1].store(0, Ordering::Release);
            }
        }
    }
}

thread_local! {
    static EXIT_GUARD: std::cell::RefCell<Option<ExitGuard>> = const { std::cell::RefCell::new(None) };
}

/// Register the calling thread for sampling under `name`. Records the tid,
/// bounds and name (a small String, not a sample ring). Registration runs
/// outside signal context, before the thread starts its normal work.
pub fn register_current_thread(name: &str) {
    let tid = current_tid();
    let (lo, hi) = stack_bounds();
    // Arm the exit-time clear first; `try_with` fails only while this thread's TLS is already
    // being destroyed, when there is nothing left to register.
    if EXIT_GUARD.try_with(|g| *g.borrow_mut() = Some(ExitGuard(tid))).is_err() {
        return;
    }
    for slot in SLOTS_TABLE.iter() {
        let seen = slot.tid.load(Ordering::Acquire);
        if seen == tid {
            slot.stack[0].store(lo, Ordering::Release);
            slot.stack[1].store(hi, Ordering::Release);
            if let Ok(mut n) = slot.name.try_lock() {
                *n = name.to_string();
            }
            return;
        }
    }
    for slot in SLOTS_TABLE.iter() {
        // Claim before writing metadata: simultaneous worker starts must not
        // both publish the same free slot. MAX is an unpublished reservation.
        if slot.tid.compare_exchange(0, u64::MAX, Ordering::AcqRel, Ordering::Acquire).is_err() {
            continue;
        }
        *slot.name.lock().unwrap() = name.to_string();
        slot.stack[0].store(lo, Ordering::Release);
        slot.stack[1].store(hi, Ordering::Release);
        slot.tid.store(tid, Ordering::Release);
        return;
    }
}

/// All live registered threads: (slot index, tid, name).
///
/// Only called from `start_inner`, when no session holds a ring, so the slot
/// of a thread that has exited (`tgkill(.., 0)` fails with ESRCH) is freed
/// here. Otherwise a dead thread registered earlier under "tick" would win
/// the `ThreadFilter::Tick` lookup and the session would sample nothing.
fn registered() -> Vec<(usize, u64, String)> {
    // SAFETY: getpid has no preconditions.
    let pid = unsafe { libc::getpid() };
    let mut out = Vec::new();
    for (i, slot) in SLOTS_TABLE.iter().enumerate() {
        let tid = slot.tid.load(Ordering::Acquire);
        if tid == 0 || tid == u64::MAX {
            continue;
        }
        // SAFETY: signal 0 only checks that the thread exists.
        let alive = unsafe {
            libc::syscall(
                libc::SYS_tgkill,
                pid as libc::c_long,
                tid as libc::c_long,
                0,
            )
        } == 0;
        if !alive {
            let _ = slot
                .tid
                .compare_exchange(tid, 0, Ordering::AcqRel, Ordering::Acquire);
            continue;
        }
        let name = slot.name.lock().unwrap().clone();
        out.push((i, tid, name));
    }
    out
}

// ---------------------------------------------------------------------------
// Signal handler
// ---------------------------------------------------------------------------

/// Gate for handler writes — sessions flip it on start/stop.
static ACTIVE: AtomicBool = AtomicBool::new(false);
// Enter before inspecting ACTIVE. SeqCst orders teardown's disabled gate and
// zero-count observation against every handler: either it is counted or it
// observes the disabled gate. The old per-slot counter began after loading a
// ring pointer and allowed teardown to free it before the handler was counted.
static HANDLERS_INFLIGHT: AtomicU64 = AtomicU64::new(0);

struct HandlerGuard;
impl Drop for HandlerGuard {
    fn drop(&mut self) {
        HANDLERS_INFLIGHT.fetch_sub(1, Ordering::SeqCst);
    }
}


/// One-shot diagnostic mailbox, independent of an active profiling session.
/// State: 0 idle, 1 requested, 2 handler writing, 3 ready. Only the requester
/// reads data, only the selected thread writes it; release/acquire publishes it.
struct Capture(UnsafeCell<RawSample>);
// SAFETY: CAPTURE_STATE transfers exclusive access to the sample.
unsafe impl Sync for Capture {}
static CAPTURE: Capture = Capture(UnsafeCell::new(RawSample::ZERO));
/// Dedicated 4 KiB scratch buffer for session-less diagnostic captures, guarded
/// by the same `CAPTURE_STATE` 1 -> 2 -> 3 handoff as [`CAPTURE`].
struct CaptureScratch(UnsafeCell<[u64; 512]>);
// SAFETY: only accessed by the single handler that wins `CAPTURE_STATE` 1 -> 2.
unsafe impl Sync for CaptureScratch {}
static CAPTURE_SCRATCH: CaptureScratch = CaptureScratch(UnsafeCell::new([0u64; 512]));
static CAPTURE_STATE: AtomicUsize = AtomicUsize::new(0);
static CAPTURE_TID: AtomicU64 = AtomicU64::new(0);

/// Capture the registered tick thread once, even without a running session.
/// Call on a diagnostic worker, never the tick thread. Signal delivery is
/// bounded to 250 ms; symbolization happens only after copying the raw sample.
pub fn capture_tick_stack() -> Result<Vec<crate::report::Frame>, String> {
    static REQUEST: Mutex<()> = Mutex::new(());
    let _request = REQUEST.try_lock().map_err(|_| "stack capture already pending")?;
    install_handler();
    require_remote_vm_read()?;
    let pid = raw_syscall(libc::SYS_getpid, [0; 6]);
    let tid = SLOTS_TABLE.iter().find_map(|slot| {
        let tid = slot.tid.load(Ordering::Acquire);
        (tid != 0 && tid != u64::MAX
            && raw_syscall(libc::SYS_tgkill, [pid as usize, tid as usize, 0, 0, 0, 0]) == 0
            && *slot.name.lock().unwrap() == "tick").then_some(tid)
    }).ok_or("no registered tick thread")?;
    if CAPTURE_STATE.load(Ordering::Acquire) == 2 {
        return Err("previous stack capture still in flight".into());
    }
    CAPTURE_TID.store(tid, Ordering::Relaxed);
    CAPTURE_STATE.store(1, Ordering::Release);
    if raw_syscall(libc::SYS_tgkill, [pid as usize, tid as usize, libc::SIGPROF as usize, 0, 0, 0]) < 0 {
        CAPTURE_STATE.store(0, Ordering::Release);
        return Err("signal tick thread failed".into());
    }
    let deadline = Instant::now() + Duration::from_millis(250);
    loop {
        if CAPTURE_STATE.load(Ordering::Acquire) == 3 {
            // SAFETY: state 3 publishes the completed sample. REQUEST excludes
            // another reader/requester; handlers cannot write until state 1.
            let sample = unsafe { *CAPTURE.0.get() };
            CAPTURE_STATE.store(0, Ordering::Release);
            let mut sym = Symbolizer::new();
            return Ok(sample.pcs[..sample.n as usize].iter().flat_map(|pc| sym.frames(*pc)).collect());
        }
        if Instant::now() >= deadline {
            // Do not reset state 2: a delayed handler may still be writing.
            let _ = CAPTURE_STATE.compare_exchange(1, 0, Ordering::AcqRel, Ordering::Acquire);
            return Err("tick thread did not answer stack capture within 250 ms".into());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Configured `max_frames` (set at `Session::start`).
static CFG_MAX_FRAMES: AtomicUsize = AtomicUsize::new(MAX_FRAMES);
/// This process's pid, cached at session start so the handler makes no `getpid` syscall per window.
static SELF_PID: AtomicI32 = AtomicI32::new(0);
/// Set when `probe_remote_read` succeeds. If false (e.g., seccomp refuses
/// `process_vm_readv`), sampling fails closed instead of dereferencing raw
/// pointers in-process.
static REMOTE_READ_OK: AtomicBool = AtomicBool::new(false);

/// How the sampler reads stack words: kernel-checked `process_vm_readv` only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StackReadMode {
    /// `process_vm_readv` on this process: a bad address is an error, not a fault.
    RemoteVm,
}

/// The stack-read mode of the sampler (`RemoteVm` only).
pub fn stack_read_mode() -> StackReadMode {
    StackReadMode::RemoteVm
}

/// Fail closed when `process_vm_readv` is blocked by seccomp/LSM.
fn require_remote_vm_read() -> Result<(), String> {
    if REMOTE_READ_OK.load(Ordering::Acquire) {
        Ok(())
    } else {
        Err(
            "process_vm_readv is refused by this kernel/seccomp policy; refusing unsafe direct \
             stack reads in signal handler (allow process_vm_readv or use external perf/eBPF)"
                .into(),
        )
    }
}

/// Copy 16 bytes of our own stack through `process_vm_readv`.
fn probe_remote_read(pid: i32) -> Result<(), isize> {
    let src = [0x5eed_0001_u64, 0x5eed_0002_u64];
    let mut dst = [0u64; 2];
    let local = libc::iovec { iov_base: dst.as_mut_ptr().cast(), iov_len: 16 };
    let remote = libc::iovec { iov_base: src.as_ptr() as *mut libc::c_void, iov_len: 16 };
    let n = raw_syscall(libc::SYS_process_vm_readv, [
        pid as usize, &local as *const _ as usize, 1,
        &remote as *const _ as usize, 1, 0,
    ]);
    if n == 16 && dst == src { Ok(()) } else { Err(n) }
}

/// Pure decision helper for tests: only a clean `process_vm_readv` copy allows sampling.
fn stack_read_mode_for(probe: Result<(), isize>) -> Result<StackReadMode, isize> {
    probe.map(|()| StackReadMode::RemoteVm)
}

/// The threads the live session signals: `(slot_index << 48) | tid`, 0 =
/// empty. The handler resolves its own tid to the *slot-table* index in one
/// pass.
static SELECTED: [AtomicU64; SLOTS] = {
    const ZERO: AtomicU64 = AtomicU64::new(0);
    [ZERO; SLOTS]
};

fn slot_index_for_tid(tid: u64) -> Option<usize> {
    for sel in SELECTED.iter() {
        let packed = sel.load(Ordering::Acquire);
        if packed != 0 && (packed & 0xFFFF_FFFF_FFFF) == tid {
            return Some((packed >> 48) as usize);
        }
    }
    None
}

unsafe extern "C" fn sigprof_handler(
    _sig: libc::c_int,
    _info: *mut libc::siginfo_t,
    ctx: *mut libc::c_void,
) {
    HANDLERS_INFLIGHT.fetch_add(1, Ordering::SeqCst);
    let _guard = HandlerGuard;
    let active = ACTIVE.load(Ordering::SeqCst);
    let capture_requested = CAPTURE_STATE.load(Ordering::Acquire) == 1;
    if !active && !capture_requested {
        return;
    }
    // SAFETY: the kernel hands us a valid ucontext_t when SA_SIGINFO is set.
    let (pc, mut fp, sp) = unsafe {
        let uc = &*(ctx as *const libc::ucontext_t);
        extract_regs(uc)
    };

    let tid = current_tid();
    let diagnostic = capture_requested && CAPTURE_TID.load(Ordering::Relaxed) == tid;
    let idx = if diagnostic {
        SLOTS_TABLE.iter().position(|s| s.tid.load(Ordering::Acquire) == tid)
    } else if active {
        slot_index_for_tid(tid)
    } else {
        None
    };
    let Some(idx) = idx else { return };
    let slot = &SLOTS_TABLE[idx];
    // The slot must still name this thread, and its bounds are zeroed when the thread that
    // registered them exits (`ExitGuard`), so a recycled tid never inherits a dead stack's range.
    if slot.tid.load(Ordering::Acquire) != tid {
        return;
    }
    let lo = slot.stack[0].load(Ordering::Acquire);
    let hi = slot.stack[1].load(Ordering::Acquire);
    if lo == 0 || hi == 0 || sp < lo || sp >= hi {
        return;
    }

    if !REMOTE_READ_OK.load(Ordering::Acquire) {
        return;
    }

    let ring_addr = if active {
        slot.ring_ptr.load(Ordering::Acquire)
    } else {
        0
    };
    let claimed_capture =
        diagnostic && CAPTURE_STATE.compare_exchange(1, 2, Ordering::AcqRel, Ordering::Acquire).is_ok();
    if ring_addr == 0 && !claimed_capture {
        return;
    }

    let tags = {
        let f = TAG_FN.load(Ordering::Relaxed);
        if f == 0 {
            Tags::default()
        } else {
            // SAFETY: the pointer was stored from a real `fn() -> Tags` in
            // `set_tag_fn`; the caller guarantees it only loads atomics.
            let f: fn() -> Tags = unsafe { std::mem::transmute::<usize, fn() -> Tags>(f) };
            f()
        }
    };

    let mut sample = RawSample {
        tid,
        tags,
        n: 0,
        truncated: false,
        pcs: [0; MAX_FRAMES],
    };
    let max = CFG_MAX_FRAMES.load(Ordering::Relaxed).min(MAX_FRAMES);
    sample.pcs[0] = pc;
    sample.n = 1;

    // Select a pre-allocated 4 KiB scratch window off the interrupted thread's
    // stack: the active ring's scratch if a session is live, otherwise the
    // exclusive diagnostic capture scratch.
    let ring = if ring_addr != 0 {
        // SAFETY: the entry guard precedes the ACTIVE check and teardown waits
        // for it before freeing rings. SIGPROF is masked during its own handler,
        // so each ring still has exactly one producer.
        Some(unsafe { &*(ring_addr as *const Ring) })
    } else {
        None
    };
    let scratch: &mut [u64; 512] = if let Some(r) = ring {
        // SAFETY: SIGPROF is masked for its own handler and `r` is bound to this tid.
        unsafe { &mut **r.scratch.get() }
    } else {
        // SAFETY: `claimed_capture` won `CAPTURE_STATE` 1 -> 2, granting exclusive access.
        unsafe { &mut *CAPTURE_SCRATCH.0.get() }
    };

    let mut reader = StackReader {
        words: scratch,
        base: 0,
        bytes: 0,
        pid: SELF_PID.load(Ordering::Relaxed),
    };

    // Frame-pointer walk: [fp] = previous frame, [fp+8] = return address.
    while (sample.n as usize) < max {
        if fp < sp || fp < lo || fp.checked_add(16).is_none_or(|end| end > hi) {
            break;
        }
        let Some((next_fp, ret)) = reader.frame(fp, hi) else {
            sample.truncated = true;
            break;
        };
        if ret == 0 {
            break;
        }
        // `[fp+8]` is the return address: the instruction *after* the call.
        // Store the call site instead so symbolization lands on the call.
        sample.pcs[sample.n as usize] = ret.saturating_sub(1);
        sample.n += 1;
        if next_fp <= fp {
            break;
        }
        fp = next_fp;
    }
    if sample.n as usize == max && fp > 0 && fp.checked_add(16).is_some_and(|end| end <= hi) {
        // There was still a plausible frame above the cut.
        sample.truncated = true;
    }
    drop(reader);
    if claimed_capture {
        // SAFETY: winning state 1->2 granted this handler exclusive write access.
        unsafe { *CAPTURE.0.get() = sample; }
        CAPTURE_STATE.store(3, Ordering::Release);
    }
    if let Some(ring) = ring {
        ring.push(sample);
    }
}

#[cfg(target_arch = "x86_64")]
fn extract_regs(uc: &libc::ucontext_t) -> (u64, u64, u64) {
    let g = &uc.uc_mcontext.gregs;
    (
        g[libc::REG_RIP as usize] as u64,
        g[libc::REG_RBP as usize] as u64,
        g[libc::REG_RSP as usize] as u64,
    )
}

#[cfg(target_arch = "aarch64")]
fn extract_regs(uc: &libc::ucontext_t) -> (u64, u64, u64) {
    (
        uc.uc_mcontext.pc,
        uc.uc_mcontext.regs[29],
        uc.uc_mcontext.sp,
    )
}

/// Install the SIGPROF handler once (stays armed for the process lifetime;
/// `ACTIVE` gates the work).
fn install_handler() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // Cache the pid and probe the stack-read path before any signal can
        // arrive: every caller of this (sessions AND session-less stack
        // captures) goes through the Once, so the handler never sees a 0 pid.
        let pid = unsafe { libc::getpid() };
        SELF_PID.store(pid, Ordering::Relaxed);
        REMOTE_READ_OK.store(
            stack_read_mode_for(probe_remote_read(pid)).is_ok(),
            Ordering::Release,
        );
        // SAFETY: installing a plain-C signal handler with sigaction; the
        // handler is reentrancy-safe for SIGPROF (the kernel blocks it while
        // it runs).
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            // Cast through the SA_SIGINFO fn-pointer type first; casting the
            // function item straight to usize is UB-ish lint territory.
            sa.sa_sigaction = sigprof_handler
                as unsafe extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void)
                as libc::sighandler_t;
            sa.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(libc::SIGPROF, &sa, std::ptr::null_mut());
        }
    });
}

// ---------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------

/// Which registered threads a session signals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThreadFilter {
    /// The thread registered under the name `tick` only (default).
    #[default]
    Tick,
    /// Every registered thread.
    All,
}

/// Sampling session parameters.
#[derive(Clone, Debug)]
pub struct SamplerConfig {
    /// Wall-clock interval between two samples of each selected thread.
    pub interval_us: u32,
    /// Stack depth limit per sample (hard cap 128).
    pub max_frames: usize,
    /// Threads to signal.
    pub threads: ThreadFilter,
    /// When set, samples of a tick are kept only if the tick was at least
    /// this long; forces `ThreadFilter::Tick`.
    pub only_ticks_over_ms: Option<u32>,
}

impl Default for SamplerConfig {
    fn default() -> Self {
        Self {
            interval_us: 4_000,
            max_frames: MAX_FRAMES,
            threads: ThreadFilter::Tick,
            only_ticks_over_ms: None,
        }
    }
}

/// tick_finished events are queued for the collector so `tick_finished`
/// never takes the aggregation mutex on the tick thread.
struct Shared {
    /// tick → wall_ns for ticks that finished since the last drain.
    tick_walls: HashMap<u64, u64>,
    /// Wall-clock map for `Profile`: every finished tick, bounded.
    all_walls: HashMap<u64, u64>,
    /// tick → stacks of ticks not yet finished.
    pending: HashMap<u64, Vec<(Vec<u64>, u64)>>,
    /// tick → wall of the recent finished ones (kept for late samples).
    finished: HashMap<u64, u64>,
    /// tick → stacks of the TOP_TICKS longest finished ticks.
    top_ticks: HashMap<u64, Vec<(Vec<u64>, u64)>>,
    /// tid → aggregated stacks (kept samples).
    stacks: HashMap<u64, HashMap<Vec<u64>, u64>>,
    /// tid → kept samples.
    counts: HashMap<u64, u64>,
    truncated: u64,
}

/// A live sampling session.
pub struct Session {
    selected: Vec<(usize, u64, String)>,
    /// Tid of the tick thread (for `only_ticks_over_ms` bookkeeping).
    tick_tid: u64,
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    timer: Option<JoinHandle<()>>,
    collector: Option<JoinHandle<()>>,
    started: Instant,
    started_ms: i64,
    interval_us: u32,
    only_ticks_over_ns: Option<u64>,
    symbolizer: Mutex<Symbolizer>,
    /// Ring overflow counters captured by `shutdown` before the rings are
    /// freed; `build_profile` reads this instead of the slots.
    dropped: u64,
}

static SESSION_LIVE: AtomicBool = AtomicBool::new(false);

/// Allocate `ring` for `slot` and publish it to the handler.
fn publish_ring(slot: &Slot, ring: Box<Ring>) {
    let ptr = Box::into_raw(ring) as usize;
    debug_assert_eq!(slot.ring_ptr.load(Ordering::Acquire), 0);
    #[cfg(debug_assertions)]
    DEBUG_RINGS_LIVE.fetch_add(1, Ordering::Relaxed);
    slot.ring_ptr.store(ptr, Ordering::Release);
}

/// Unpublish the slot's ring and free it. The caller must have stopped the
/// timer and waited for every handler ([`wait_inflight`]).
fn unpublish_ring(slot: &Slot) -> Option<Box<Ring>> {
    let ptr = slot.ring_ptr.swap(0, Ordering::AcqRel) as *mut Ring;
    if ptr.is_null() {
        return None;
    }
    #[cfg(debug_assertions)]
    DEBUG_RINGS_LIVE.fetch_sub(1, Ordering::Relaxed);
    // SAFETY: came from `Box::into_raw` in `publish_ring`; the inflight
    // guarantee makes this the only live reference.
    Some(unsafe { Box::from_raw(ptr) })
}

/// Wait until no handler holds a published ring of any slot.
fn wait_inflight() {
    loop {
        let live = HANDLERS_INFLIGHT.load(Ordering::SeqCst);
        if live == 0 {
            return;
        }
        std::thread::yield_now();
    }
}

impl Session {
    /// Start sampling. `Err` if another session is live or no registered
    /// thread matches the filter.
    pub fn start(config: SamplerConfig) -> Result<Session, String> {
        if SESSION_LIVE.swap(true, Ordering::AcqRel) {
            return Err("a profiler session is already running".into());
        }
        let result = Self::start_inner(config);
        if result.is_err() {
            SESSION_LIVE.store(false, Ordering::Release);
        }
        result
    }

    fn start_inner(mut config: SamplerConfig) -> Result<Session, String> {
        if config.only_ticks_over_ms.is_some() {
            config.threads = ThreadFilter::Tick;
        }
        config.interval_us = config.interval_us.max(50);
        config.max_frames = config.max_frames.clamp(1, MAX_FRAMES);

        let all = registered();
        let selected: Vec<(usize, u64, String)> = match config.threads {
            ThreadFilter::All => all.clone(),
            ThreadFilter::Tick => {
                let tick = all.iter().find(|(_, _, n)| n == "tick");
                match tick {
                    Some(t) => vec![t.clone()],
                    // No thread called "tick": the first registered one wins.
                    None => all.first().cloned().into_iter().collect(),
                }
            }
        };
        if selected.is_empty() {
            return Err("no registered threads: call register_current_thread first".into());
        }

        install_handler();
        require_remote_vm_read()?;
        // install_handler's Once already cached the pid and probed process_vm_readv
        // (before the handler is installed), so session-less captures work too.
        let pid = SELF_PID.load(Ordering::Relaxed);
        for sel in SELECTED.iter() {
            sel.store(0, Ordering::Release);
        }
        // Allocate the rings now and publish them before the timer thread
        // exists, so the handler can never see a half-published selection.
        for (slot_idx, _, name) in &selected {
            let cap = if name == "tick" {
                RING_CAP
            } else {
                RING_CAP_WORKER
            };
            publish_ring(&SLOTS_TABLE[*slot_idx], Box::new(Ring::new(cap)));
        }
        for (i, sel) in selected.iter().enumerate() {
            SELECTED[i].store(((sel.0 as u64) << 48) | sel.1, Ordering::Release);
        }
        CFG_MAX_FRAMES.store(config.max_frames, Ordering::Relaxed);

        let tick_tid = selected
            .iter()
            .find(|(_, _, n)| n == "tick")
            .map(|(_, t, _)| *t)
            .unwrap_or(selected[0].1);

        let shared = Arc::new(Mutex::new(Shared {
            tick_walls: HashMap::new(),
            all_walls: HashMap::new(),
            pending: HashMap::new(),
            finished: HashMap::new(),
            top_ticks: HashMap::new(),
            stacks: HashMap::new(),
            counts: HashMap::new(),
            truncated: 0,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let only_ticks_over_ns = config.only_ticks_over_ms.map(|ms| ms as u64 * 1_000_000);

        // -- timer thread -----------------------------------------------------
        let timer = {
            let stop = Arc::clone(&stop);
            let tids: Vec<u64> = selected.iter().map(|(_, tid, _)| *tid).collect();
            let interval = Duration::from_micros(config.interval_us as u64);
            std::thread::Builder::new()
                .name("profiler-timer".into())
                .spawn(move || {
                    let mut next = Instant::now();
                    while !stop.load(Ordering::Relaxed) {
                        next += interval;
                        let delay = next.saturating_duration_since(Instant::now());
                        if delay.is_zero() {
                            next = Instant::now();
                        } else {
                            std::thread::sleep(delay);
                        }
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        for &tid in &tids {
                            // SAFETY: plain syscall, no pointers.
                            unsafe {
                                libc::syscall(
                                    libc::SYS_tgkill,
                                    pid as libc::c_long,
                                    tid as libc::c_long,
                                    libc::SIGPROF as libc::c_long,
                                );
                            }
                        }
                    }
                })
                .map_err(|e| {
                    // The timer never started: take the published rings back
                    // before reporting, so a failed start leaks nothing.
                    ACTIVE.store(false, Ordering::SeqCst);
                    for sel in SELECTED.iter() {
                        sel.store(0, Ordering::Release);
                    }
                    wait_inflight();
                    for (slot_idx, _, _) in &selected {
                        let _ = unpublish_ring(&SLOTS_TABLE[*slot_idx]);
                    }
                    format!("spawn profiler-timer: {e}")
                })?
        };

        // -- collector thread ---------------------------------------------------
        let collector = {
            let shared = Arc::clone(&shared);
            let stop_col = Arc::clone(&stop);
            let selected_col = selected.clone();
            let only_ns = only_ticks_over_ns;
            let spawned = std::thread::Builder::new()
                .name("profiler-collector".into())
                .spawn(move || {
                    loop {
                        std::thread::sleep(DRAIN_EVERY);
                        drain_once(&selected_col, tick_tid, only_ns, &shared);
                        if stop_col.load(Ordering::Relaxed) {
                            // Final drains — signals may still be in flight.
                            std::thread::sleep(Duration::from_millis(10));
                            drain_once(&selected_col, tick_tid, only_ns, &shared);
                            drain_once(&selected_col, tick_tid, only_ns, &shared);
                            return;
                        }
                    }
                });
            match spawned {
                Ok(c) => c,
                Err(e) => {
                    // No collector → the timer would signal forever; stop and
                    // reap it, then take the rings back before reporting.
                    ACTIVE.store(false, Ordering::SeqCst);
                    for sel in SELECTED.iter() {
                        sel.store(0, Ordering::Release);
                    }
                    stop.store(true, Ordering::SeqCst);
                    let _ = timer.join();
                    wait_inflight();
                    for (slot_idx, _, _) in &selected {
                        let _ = unpublish_ring(&SLOTS_TABLE[*slot_idx]);
                    }
                    return Err(format!("spawn profiler-collector: {e}"));
                }
            }
        };

        ACTIVE.store(true, Ordering::SeqCst);
        Ok(Session {
            selected,
            tick_tid,
            shared,
            stop,
            timer: Some(timer),
            collector: Some(collector),
            started: Instant::now(),
            started_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0),
            interval_us: config.interval_us,
            only_ticks_over_ns,
            symbolizer: Mutex::new(Symbolizer::new()),
            dropped: 0,
        })
    }

    /// Record a finished tick. `wall_ns` decides whether samples of `tick`
    /// are kept under `only_ticks_over_ms` and ranks the 32-longest-tick
    /// table. Cheap: one mutex and one map insert.
    pub fn tick_finished(&self, tick: u64, wall_ns: u64) {
        let mut sh = self.shared.lock().unwrap();
        sh.tick_walls.insert(tick, wall_ns);
        sh.all_walls.insert(tick, wall_ns);
        if sh.all_walls.len() > FINISHED_CAP {
            if let Some(min) = sh.all_walls.keys().min().copied() {
                sh.all_walls.remove(&min);
            }
        }
    }

    /// Snapshot without stopping the session: drains the rings once more and
    /// symbolizes everything collected so far.
    pub fn snapshot(&self) -> Profile {
        drain_once(
            &self.selected,
            self.tick_tid,
            self.only_ticks_over_ns,
            &self.shared,
        );
        self.build_profile()
    }

    /// Stop sampling and return the profile.
    pub fn stop(mut self) -> Profile {
        self.shutdown();
        self.build_profile()
    }

    fn shutdown(&mut self) {
        // 1. No new samples: drop the gate and the selection.
        ACTIVE.store(false, Ordering::SeqCst);
        for sel in SELECTED.iter() {
            sel.store(0, Ordering::Release);
        }
        // 2. Stop signalling, then join the timer so no further handler can
        //    start.
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.timer.take() {
            let _ = t.join();
        }
        // 3. Wait out handlers that were already in flight when the timer
        //    stopped. They may still hold a published ring pointer.
        wait_inflight();
        // 4. Read the ring-level dropped counters while the rings are alive.
        let mut dropped = 0u64;
        for (slot_idx, _, _) in &self.selected {
            let r = SLOTS_TABLE[*slot_idx].ring_ptr.load(Ordering::Acquire);
            if r != 0 {
                // SAFETY: published by `publish_ring`; still owned here.
                let r = unsafe { &*(r as *const Ring) };
                dropped += r.dropped.load(Ordering::Relaxed);
            }
        }
        self.dropped = dropped;
        // 5. Join the collector: its own drains stop before the rings are
        //    taken back, so it is never reading a freed slot.
        if let Some(c) = self.collector.take() {
            let _ = c.join();
        }
        // 6. Free the rings; nothing can write or read them now.
        for (slot_idx, _, _) in &self.selected {
            let _ = unpublish_ring(&SLOTS_TABLE[*slot_idx]);
        }
    }

    fn build_profile(&self) -> Profile {
        let sh = self.shared.lock().unwrap();
        let mut sym = self.symbolizer.lock().unwrap();
        // Pick up modules mapped and JIT perf-map entries emitted mid-session.
        sym.refresh();
        let mut threads = Vec::with_capacity(self.selected.len());
        let total_truncated = sh.truncated;
        let mut total_samples = 0u64;
        let mut slow_ticks: Vec<SlowTick> = Vec::new();
        for (_, tid, name) in &self.selected {
            let mut set = SampleSet {
                samples: *sh.counts.get(tid).unwrap_or(&0),
                ..SampleSet::default()
            };
            if let Some(stacks) = sh.stacks.get(tid) {
                set.stacks = stacks.iter().map(|(pcs, n)| (pcs.clone(), *n)).collect();
            }
            total_samples += set.samples;
            if *tid == self.tick_tid {
                // The top-32 table plus still-unfinished tick buckets hold
                // this thread's per-tick stack lists.
                set.per_tick = sh.top_ticks.clone();
                for (tick, stacks) in &sh.pending {
                    set.per_tick.entry(*tick).or_insert_with(|| stacks.clone());
                }
            }
            let (tree, slow) = aggregate(&set, &sh.all_walls, |pc| sym.frames(pc));
            if *tid == self.tick_tid {
                slow_ticks = slow;
            }
            threads.push(ThreadProfile {
                name: name.clone(),
                tid: *tid,
                samples: set.samples,
                tree,
            });
        }
        // Ring-level overflow counters: captured by `shutdown` before the
        // rings were freed, or read live by `snapshot`.
        let mut total_dropped = self.dropped;
        for (slot_idx, _, _) in &self.selected {
            let r = SLOTS_TABLE[*slot_idx].ring_ptr.load(Ordering::Acquire);
            if r != 0 {
                // SAFETY: published by `publish_ring`; a live session owns it
                // until `shutdown` unpublishes and frees it.
                let r = unsafe { &*(r as *const Ring) };
                total_dropped += r.dropped.load(Ordering::Relaxed);
            }
        }
        slow_ticks.sort_by(|a, b| b.wall_ns.cmp(&a.wall_ns));
        slow_ticks.truncate(TOP_TICKS);
        let denom = total_samples.max(1) as f64;
        Profile {
            threads,
            slow_ticks,
            dropped_samples: total_dropped,
            truncated_stacks_pct: total_truncated as f64 / denom * 100.0,
            symbols: sym.quality(),
            interval_us: self.interval_us,
            started_ms: self.started_ms,
            duration_ms: self.started.elapsed().as_millis() as u64,
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // `stop()` already ran `shutdown` (it took the handles).
        if self.timer.is_some() || self.collector.is_some() {
            self.shutdown();
        }
        SESSION_LIVE.store(false, Ordering::Release);
    }
}

/// One collector pass: drain every selected ring, fold samples into stacks,
/// pending buckets and the longest-tick bookkeeping.
fn drain_once(
    selected: &[(usize, u64, String)],
    tick_tid: u64,
    only_ns: Option<u64>,
    shared: &Arc<Mutex<Shared>>,
) {
    // Serialize snapshot and collector drains: the rings have one consumer,
    // not one consumer per caller. No sampled-thread handler takes this lock.
    let mut sh = shared.lock().unwrap();
    let mut batch: Vec<RawSample> = Vec::with_capacity(4096);
    for (slot_idx, _, _) in selected {
        let slot = &SLOTS_TABLE[*slot_idx];
        let ptr = slot.ring_ptr.load(Ordering::Acquire);
        if ptr != 0 {
            // SAFETY: published by `publish_ring`; a live session keeps the
            // ring alive (see `shutdown`), and an idle process has none.
            let ring = unsafe { &*(ptr as *const Ring) };
            ring.drain(&mut |s| batch.push(s));
        }
    }
    if batch.is_empty() {
        // Still flush tick_walls so pending buckets close.
        flush_ticks(tick_tid, only_ns, &mut sh);
        return;
    }
    for s in &batch {
        if s.truncated {
            sh.truncated += 1;
        }
        let pcs = s.pcs[..s.n as usize].to_vec();
        if s.tid != tick_tid {
            // Selected non-tick threads are always kept.
            add_stack(&mut sh, s.tid, pcs, 1);
            continue;
        }
        // Tick thread: bucket the sample under its tick for the per-tick
        // table, then decide keep/drop.
        match only_ns {
            None => {
                add_stack(&mut sh, s.tid, pcs.clone(), 1);
                if sh.finished.contains_key(&s.tags.tick) {
                    // Late sample for a closed tick: enrich its top-32
                    // entry, or drop the per-tick copy if the tick fell
                    // below the cut (still counted above).
                    if let Some(entry) = sh.top_ticks.get_mut(&s.tags.tick) {
                        entry.push((pcs, 1));
                    }
                } else {
                    sh.pending.entry(s.tags.tick).or_default().push((pcs, 1));
                }
            }
            Some(thresh) => {
                // Slow-only mode: the tick's wall decides. Unknown yet →
                // wait in pending; closed → keep or drop now.
                match sh.finished.get(&s.tags.tick).copied() {
                    Some(wall) if wall >= thresh => {
                        add_stack(&mut sh, s.tid, pcs.clone(), 1);
                        if let Some(entry) = sh.top_ticks.get_mut(&s.tags.tick) {
                            entry.push((pcs, 1));
                        }
                    }
                    Some(_) => {}
                    None => {
                        sh.pending.entry(s.tags.tick).or_default().push((pcs, 1));
                    }
                }
            }
        }
        if sh.pending.len() > PENDING_CAP {
            if let Some(min) = sh.pending.keys().min().copied() {
                sh.pending.remove(&min);
            }
        }
    }
    flush_ticks(tick_tid, only_ns, &mut sh);
}

/// Add `n` samples of one stack to a tid's aggregate and kept count.
fn add_stack(sh: &mut Shared, tid: u64, pcs: Vec<u64>, n: u64) {
    *sh.stacks.entry(tid).or_default().entry(pcs).or_default() += n;
    *sh.counts.entry(tid).or_default() += n;
}

/// Close ticks that reported `tick_finished`: move their pending stacks
/// into the top-32 table and, in slow-only mode, decide keep/drop.
fn flush_ticks(tick_tid: u64, only_ns: Option<u64>, sh: &mut Shared) {
    let done: Vec<(u64, u64)> = sh.tick_walls.drain().collect();
    for (tick, wall) in done {
        sh.finished.insert(tick, wall);
        if sh.finished.len() > FINISHED_CAP {
            if let Some(min) = sh.finished.keys().min().copied() {
                sh.finished.remove(&min);
            }
        }
        let Some(stacks) = sh.pending.remove(&tick) else {
            continue;
        };
        match only_ns {
            // Slow-only mode: kept or dropped by the tick's wall time.
            Some(thresh) => {
                if wall >= thresh {
                    for (pcs, n) in &stacks {
                        *sh.stacks
                            .entry(tick_tid)
                            .or_default()
                            .entry(pcs.clone())
                            .or_default() += n;
                        *sh.counts.entry(tick_tid).or_default() += n;
                    }
                    sh.top_ticks.insert(tick, stacks);
                }
            }
            // Normal mode: stacks were already aggregated on arrival; the
            // finished entry only feeds the longest-tick table.
            None => {
                sh.top_ticks.insert(tick, stacks);
            }
        }
        prune_top_ticks(sh);
    }
}

/// Keep `top_ticks` at the TOP_TICKS longest finished ticks.
fn prune_top_ticks(sh: &mut Shared) {
    while sh.top_ticks.len() > TOP_TICKS {
        let evict = sh
            .top_ticks
            .keys()
            .min_by_key(|t| sh.finished.get(t).copied().unwrap_or(0))
            .copied();
        match evict {
            Some(t) => {
                sh.top_ticks.remove(&t);
            }
            None => break,
        }
    }
}

#[cfg(test)]
mod safety_tests {
    use super::*;

    #[test]
    fn stack_reader_handles_faults_and_overflow_without_dereferencing() {
        let pid = unsafe { libc::getpid() };
        let mut words = [0u64; 512];
        let mut reader = StackReader { words: &mut words, base: 0, bytes: 0, pid };
        let frame = [123_u64, 456];
        let fp = frame.as_ptr() as u64;
        assert_eq!(reader.frame(fp, fp + 16), Some((123, 456)));
        assert_eq!(reader.frame(u64::MAX - 7, u64::MAX), None);
        // SAFETY: anonymous PROT_NONE mapping is only passed to the kernel
        // read helper, never dereferenced. It remains mapped until munmap.
        unsafe {
            let page = libc::mmap(std::ptr::null_mut(), 4096, libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0);
            assert_ne!(page, libc::MAP_FAILED);
            assert_eq!(reader.frame(page as u64, page as u64 + 4096), None);
            assert_eq!(libc::munmap(page, 4096), 0);
        }
    }

    #[test]
    fn all_thread_ring_budget_stays_below_seventy_mib() {
        let bytes = std::mem::size_of::<RawSample>();
        assert_eq!(bytes, 1064);
        assert!(bytes * (RING_CAP + (SLOTS - 1) * RING_CAP_WORKER) < 70 * 1024 * 1024);
    }

    /// R6-54: a registered thread's stack bounds must not outlive the thread. The kernel recycles
    /// its tid, and the handler would walk the new thread against the dead stack's range.
    #[test]
    fn exited_thread_leaves_no_stack_bounds_behind() {
        let bounds_of = |tid: u64| {
            SLOTS_TABLE
                .iter()
                .find(|s| s.tid.load(Ordering::Acquire) == tid)
                .map(|s| (s.stack[0].load(Ordering::Acquire), s.stack[1].load(Ordering::Acquire)))
        };
        let (tid, live) = std::thread::spawn(move || {
            register_current_thread("exit-probe");
            let tid = current_tid();
            (tid, bounds_of(tid))
        })
        .join()
        .expect("probe thread");
        let (lo, hi) = live.expect("registered thread owns a slot");
        assert!(lo != 0 && hi > lo, "registered bounds are live while the thread runs: {lo:#x}..{hi:#x}");
        assert_eq!(bounds_of(tid), Some((0, 0)), "bounds must be cleared once the thread has exited");
    }
}

#[cfg(test)]
mod stack_read_tests {
    use super::*;

    /// A refused copy (`-EPERM` from a seccomp filter) or a short copy fails
    /// closed; only a clean `process_vm_readv` copy allows sampling.
    #[test]
    fn refused_or_short_probe_fails_closed() {
        assert_eq!(stack_read_mode_for(Err(-1)), Err(-1));
        assert_eq!(stack_read_mode_for(Err(-38)), Err(-38));
        assert_eq!(stack_read_mode_for(Err(8)), Err(8));
        assert_eq!(stack_read_mode_for(Ok(())), Ok(StackReadMode::RemoteVm));
    }

    /// A session-less capture (the watchdog path) must still walk past the
    /// first frame: the pid/probe init lives in `install_handler`'s Once, not
    /// only `Session::start`, or `process_vm_readv(0,…)` → ESRCH truncates it.
    #[test]
    fn sessionless_capture_returns_more_than_one_frame() {
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let tick = {
            let stop = Arc::clone(&stop);
            std::thread::Builder::new().name("tick".into()).spawn(move || {
                register_current_thread("tick");
                while !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }).expect("spawn tick")
        };
        std::thread::sleep(Duration::from_millis(20)); // let it register + settle in sleep
        let frames = capture_tick_stack().expect("capture");
        stop.store(true, Ordering::Relaxed);
        let _ = tick.join();
        assert!(frames.len() > 1, "a session-less capture must walk past the sampled pc: {frames:?}");
    }
}
