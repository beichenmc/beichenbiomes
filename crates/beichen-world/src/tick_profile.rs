//! Opt-in fleet timings on the tick thread. Phases are inclusive, so do not sum
//! parents with their children. Reentrant calls count once per outer scope.

use mc_data::block::Block;
use std::cell::{Cell, RefCell};
use std::time::Instant;

#[derive(Clone, Copy)]
pub enum Phase {
    Scheduled,
    Tickets,
    BlockCollect,
    BlockDrain,
    FluidCollect,
    FluidDrain,
    FluidTick,
    SlopeSearch,
    Neighbors,
    Shape,
    Postprocess,
    LightInit,
    LightFlush,
    BlockPackets,
    LightPackets,
    Install,
}

const N: usize = Phase::Install as usize + 1;
const NAMES: [&str; N] = [
    "scheduled", "tickets", "block_collect", "block_drain", "fluid_collect",
    "fluid_drain", "fluid_tick", "slope_search", "neighbors", "shape",
    "postprocess", "light_init", "light_flush", "block_packets", "light_packets",
    "install",
];

#[derive(Clone, Copy, Default)]
struct Sample {
    calls: u64,
    ns: u64,
}

thread_local! {
    static ACTIVE: Cell<u32> = const { Cell::new(0) };
    static BLOCKS: RefCell<Vec<Sample>> =
        RefCell::new(vec![Sample::default(); Block::count()]);
    static SAMPLES: [Cell<Sample>; N] = const {
        [const { Cell::new(Sample { calls: 0, ns: 0 }) }; N]
    };
}

/// The guard must close on the thread that opened it.
#[must_use]
pub struct Guard {
    slot: usize,
    start: Option<Instant>,
    _local: std::marker::PhantomData<*const ()>,
}

impl Guard {
    #[inline]
    pub fn new(phase: Phase) -> Self {
        let slot = phase as usize;
        let bit = 1 << slot;
        let active = ACTIVE.get();
        ACTIVE.set(active | bit);
        Self {
            slot,
            start: (active & bit == 0).then(Instant::now),
            _local: std::marker::PhantomData,
        }
    }
}

impl Drop for Guard {
    #[inline]
    fn drop(&mut self) {
        if let Some(start) = self.start {
            let ns = start.elapsed().as_nanos() as u64;
            ACTIVE.set(ACTIVE.get() & !(1 << self.slot));
            SAMPLES.with(|slots| {
                let slot = &slots[self.slot];
                let prev = slot.get();
                slot.set(Sample { calls: prev.calls + 1, ns: prev.ns + ns });
            });
        }
    }
}

/// Per-kind work in the scheduled block drain, including stale entries. The
/// histogram is indexed by the bounded registry, not by position or tick.
#[must_use]
pub(crate) struct BlockGuard(Block, Instant);

impl BlockGuard {
    pub(crate) fn new(block: Block) -> Self {
        Self(block, Instant::now())
    }
}

impl Drop for BlockGuard {
    fn drop(&mut self) {
        let ns = self.1.elapsed().as_nanos() as u64;
        BLOCKS.with_borrow_mut(|blocks| {
            let item = &mut blocks[self.0.0 as usize];
            item.calls += 1;
            item.ns += ns;
        });
    }
}

fn take() -> [Sample; N] {
    SAMPLES.with(|slots| std::array::from_fn(|i| slots[i].take()))
}

/// Keep aligned measurements for the worst scheduled tick, not an imaginary
/// tick constructed from independent maxima. No allocation until reporting.
pub struct Summary {
    total: [Sample; N],
    peak_ns: [u64; N],
    worst: [Sample; N],
    worst_blocks: Vec<Sample>,
    tick: Option<u32>,
}

impl Summary {
    pub fn start() -> Self {
        take(); // discard startup and warmup
        BLOCKS.with_borrow_mut(|blocks| blocks.fill(Sample::default()));
        Self {
            total: [Sample::default(); N],
            peak_ns: [0; N],
            worst: [Sample::default(); N],
            worst_blocks: vec![Sample::default(); Block::count()],
            tick: None,
        }
    }

    /// Fold this tick into the summary and return its inclusive phase times
    /// in the same order as `rows`. The deadline decision comes afterwards.
    pub fn finish_tick(&mut self, tick: u32) -> [u64; N] {
        let samples = take();
        let scheduled = Phase::Scheduled as usize;
        BLOCKS.with_borrow_mut(|blocks| {
            if samples[scheduled].ns > self.worst[scheduled].ns {
                self.worst = samples;
                self.tick = Some(tick);
                std::mem::swap(blocks, &mut self.worst_blocks);
            }
            blocks.fill(Sample::default());
        });
        for (i, sample) in samples.iter().enumerate() {
            self.total[i].calls += sample.calls;
            self.total[i].ns += sample.ns;
            self.peak_ns[i] = self.peak_ns[i].max(sample.ns);
        }
        samples.map(|s| s.ns)
    }

    /// Scheduled block kind, calls and inclusive ns on the same worst tick.
    pub fn worst_blocks(&self) -> Vec<(&'static str, u64, u64)> {
        self.worst_blocks.iter().enumerate()
            .filter(|(_, s)| s.calls > 0)
            .map(|(i, s)| (Block(i as u16).name(), s.calls, s.ns))
            .collect()
    }

    pub fn worst_tick(&self) -> Option<u32> {
        self.tick
    }

    /// Phase, calls, total ns, peak ns in any tick, calls and ns on worst scheduled tick.
    pub fn rows(&self) -> [(&'static str, u64, u64, u64, u64, u64); N] {
        std::array::from_fn(|i| {
            let total = self.total[i];
            let worst = self.worst[i];
            (NAMES[i], total.calls, total.ns, self.peak_ns[i], worst.calls, worst.ns)
        })
    }
}
