//! Tick watchdog probes — the `BlockPos` half of the server's tick-position
//! telemetry. World tick code publishes the position it's ticking here so a
//! wedged tick thread stays inspectable (vanilla `ServerWatchdog` analogue;
//! the phase half + the watchdog daemon live in `beichen_server::tick`).
//!
//! Probes are relaxed atomic stores — cheap enough to keep in hot loops.

use std::sync::atomic::{AtomicI64, Ordering};

use mc_data::math::BlockPos;

const POS_NONE: i64 = i64::MAX;

/// Currently-ticked block, packed vanilla-style (`BlockPos.asLong`:
/// x<<38 | z<<12 | y). `POS_NONE` when no block context applies.
static POS: AtomicI64 = AtomicI64::new(POS_NONE);

fn pack_pos(p: BlockPos) -> i64 {
    ((p.x as i64 & 0x3FF_FFFF) << 38) | ((p.z as i64 & 0x3FF_FFFF) << 12) | (p.y as i64 & 0xFFF)
}

/// Inverse of `pack_pos` (watchdog reporting).
fn unpack_pos(v: i64) -> BlockPos {
    BlockPos::new(
        (v >> 38) as i32,
        ((v << 52) >> 52) as i32,
        ((v << 26) >> 38) as i32,
    )
}
#[inline]
pub fn set_pos(p: BlockPos) {
    POS.store(pack_pos(p), Ordering::Relaxed);
}

/// Clear the published position (`tick.rs::set_phase` resets context).
#[inline]
pub fn clear_pos() {
    POS.store(POS_NONE, Ordering::Relaxed);
}

/// Read the last published block position (`None` outside tick drains).
pub fn pos() -> Option<BlockPos> {
    let v = POS.load(Ordering::Relaxed);
    (v != POS_NONE).then(|| unpack_pos(v))
}
