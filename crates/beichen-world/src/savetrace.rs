//! Test hook: the order in which the writes of an autosave cycle are queued, and the order in which they reach the disk.
//!
//! Off by default: [`record`] is one relaxed atomic load when nothing is armed. A test calls [`arm`] before the cycle and
//! [`take`] after it (and after the writers have drained, `fswriter::drain`). Events are plain strings, one per write:
//! `queued|written player <uuid>`, `queued|written chunk <x> <z>`, `queued|written entity <x> <z>`, `queued|written level.dat`.
//! `queued` is the tick thread handing the write to its writer; `written` is the writer's completion.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

static ARMED: AtomicBool = AtomicBool::new(false);
static EVENTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Start recording, discarding anything recorded before.
pub fn arm() {
    EVENTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    ARMED.store(true, Ordering::Release);
}

/// Stop recording and return the events in the order they were recorded.
pub fn take() -> Vec<String> {
    ARMED.store(false, Ordering::Release);
    std::mem::take(&mut *EVENTS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Record one event while armed; the closure runs only then.
pub(crate) fn record(event: impl FnOnce() -> String) {
    if ARMED.load(Ordering::Relaxed) {
        EVENTS.lock().unwrap_or_else(|e| e.into_inner()).push(event());
    }
}
