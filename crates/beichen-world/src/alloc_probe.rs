//! Test-only allocation counter for the per-tick/per-position perf guards
//! (AGENTS rule 11). Compiled under `cfg(test)` only, so it never reaches a
//! production binary.
//!
//! The counting allocator wraps the system allocator and bumps a THREAD-LOCAL
//! counter on every `alloc`/`alloc_zeroed`/`realloc`. Thread-local, not global:
//! `cargo test` runs tests in parallel in one process, and a global counter
//! would be polluted by every other test's allocations inside the measured
//! window. Each guard then reads [`allocations`] around its own hot loop and
//! pins "this path does not allocate", which no wall-clock ceiling can do
//! reliably on a shared box.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
}

fn bump() {
    // `try_with`: a thread-local access during TLS teardown must not panic.
    let _ = ALLOCS.try_with(|c| c.set(c.get() + 1));
}

struct Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        bump();
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        bump();
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        bump();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Allocations seen on THIS thread since process start (monotonic).
pub fn allocations() -> usize {
    ALLOCS.with(|c| c.get())
}
