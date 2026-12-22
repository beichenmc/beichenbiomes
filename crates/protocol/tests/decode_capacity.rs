//! Client-controlled collection counts must not amplify the initial reservation.
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use mc_protocol::item::{component_id, Filterable, Slot};
use mc_protocol::packets::play_serverbound::{SetGameRule, SetGameRuleEntry};
use mc_protocol::{Decode, Encode, Text, VarInt};

thread_local! {
    static TRACKING: Cell<bool> = const { Cell::new(false) };
    static PEAK: Cell<usize> = const { Cell::new(0) };
}

struct TrackingAllocator;

#[global_allocator]
static ALLOCATOR: TrackingAllocator = TrackingAllocator;

unsafe impl GlobalAlloc for TrackingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            let _ = TRACKING.try_with(|tracking| {
                if tracking.get() {
                    let _ = PEAK.try_with(|peak| peak.set(peak.get().max(layout.size())));
                }
            });
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
    }
}

struct StopTracking;

impl Drop for StopTracking {
    fn drop(&mut self) {
        TRACKING.with(|tracking| tracking.set(false));
    }
}

fn peak_allocation<T>(f: impl FnOnce() -> T) -> (T, usize) {
    PEAK.with(|peak| peak.set(0));
    TRACKING.with(|tracking| tracking.set(true));
    let _stop = StopTracking;
    let result = f();
    (result, PEAK.with(Cell::get))
}

#[test]
fn written_book_pages_cap_initial_reservation_at_vanilla_limit() {
    // ByteBufCodecs caps the initial collection capacity at 65,536.
    // 65,537 is large enough to expose the old reservation while staying small
    // enough that the failing-first run cannot OOM the test host.
    let count = 65_537usize;
    let mut payload = Vec::new();
    payload.extend([0, 0]); // empty raw/filtered title
    payload.push(0); // empty author
    payload.push(0); // generation
    VarInt(count as i32).encode(&mut payload);
    payload.resize(payload.len() + count, 0); // invalid first page + padding

    let mut wire = Vec::new();
    VarInt(1).encode(&mut wire); // stack count
    VarInt(1).encode(&mut wire); // stone
    VarInt(1).encode(&mut wire); // one added component
    VarInt(0).encode(&mut wire); // no removals
    VarInt(component_id("written_book_content").unwrap()).encode(&mut wire);
    VarInt(payload.len() as i32).encode(&mut wire);
    wire.extend(payload);

    let (decoded, peak) = peak_allocation(|| Slot::decode_untrusted(&mut wire.as_slice()));
    assert!(decoded.is_err(), "the zero padding is not a valid text component");
    let vanilla_cap = 65_536 * size_of::<Filterable<Text>>();
    assert!(peak <= vanilla_cap, "initial reservation {peak} B exceeds vanilla cap {vanilla_cap} B");
}

#[test]
fn game_rule_entries_cap_initial_reservation_at_vanilla_limit() {
    let count = 65_537usize;
    let mut wire = Vec::new();
    VarInt(count as i32).encode(&mut wire);
    wire.resize(wire.len() + count * 2, 0x80); // passes the two-byte floor, invalid first VarInt

    let (decoded, peak) = peak_allocation(|| SetGameRule::decode(&mut wire.as_slice()));
    assert!(decoded.is_err(), "an unterminated VarInt must be rejected");
    let vanilla_cap = 65_536 * size_of::<SetGameRuleEntry>();
    assert!(peak <= vanilla_cap, "initial reservation {peak} B exceeds vanilla cap {vanilla_cap} B");
}
