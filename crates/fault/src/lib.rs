//! Panic policy for the production binary.
//!
//! `panic = "unwind"` lets a panic reach the recovery boundaries that catch it
//! (the chunk-generation step, the fs-writer job, the tick loop, the tick fault
//! save). Unwinding everywhere else would be worse than the old `abort`: a
//! worker thread that unwinds silently drops its channel and every request
//! queued to it is lost. So the panic hook aborts a panic unless it happens
//! inside one of those boundaries ([`recoverable`]) or inside a tokio task,
//! whose panics tokio catches and reports as a `JoinError`.
//!
//! The `tokio` feature adds "inside a tokio task" to the recoverable cases.
//! Only the server binary enables it; guest builds (`plugins/`, wasm32) leave
//! it off, so no non-wasm tokio enters their dependency graph.
//!
//! Every panic is printed to stderr first, with the thread name, the location,
//! the message and a backtrace, so an abort is still diagnosable.

use std::any::Any;
use std::cell::Cell;
use std::io::Write;
use std::panic::{self, AssertUnwindSafe};

thread_local! {
    /// Nesting depth of [`recoverable`] on this thread.
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    // The supervisor retains the structured server log, not necessarily stderr.
    static PANIC_SITE: Cell<Option<String>> = const { Cell::new(None) };
}

/// Install the process panic hook. Call once, first thing in `main`.
pub fn install_hook() {
    panic::set_hook(Box::new(|info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("<unnamed>");
        let at = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "<unknown location>".into());
        let fatal = !recoverable_here();
        let backtrace = std::backtrace::Backtrace::force_capture();
        let outcome = if fatal {
            "no recovery boundary: aborting the process"
        } else {
            "recovery boundary: continuing"
        };
        // Synchronous and unbuffered: the process may abort right after this.
        // `writeln!` rather than `eprintln!`, which would panic on a closed stderr.
        let _ = writeln!(
            std::io::stderr(),
            "thread '{name}' panicked at {at}: {}\n{outcome}\n{backtrace}",
            payload_message(info.payload()),
        );
        if fatal {
            std::process::abort();
        }
        let _ = PANIC_SITE.try_with(|site| site.set(Some(at)));
    }));
}

/// Consume the most recent panic site on this thread, e.g. for the fault-save log.
pub fn take_panic_site() -> Option<String> {
    PANIC_SITE.with(Cell::take)
}

/// Run `f` as a recovery boundary: a panic inside it is caught and returned as
/// its message instead of reaching the panic hook's abort. Only use this where
/// the caller turns the `Err` into a defined outcome (a failed entry, a logged
/// job, a fail-stop save).
pub fn recoverable<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    DEPTH.with(|d| d.set(d.get() + 1));
    let outcome = panic::catch_unwind(AssertUnwindSafe(f));
    DEPTH.with(|d| d.set(d.get() - 1));
    outcome.map_err(|payload| payload_message(payload.as_ref()))
}

/// Whether a panic on this thread right now has a recovery boundary to reach.
fn recoverable_here() -> bool {
    DEPTH.try_with(|d| d.get() > 0).unwrap_or(false) || in_task_runtime()
}

#[cfg(feature = "tokio")]
fn in_task_runtime() -> bool {
    tokio::runtime::Handle::try_current().is_ok()
}

#[cfg(not(feature = "tokio"))]
fn in_task_runtime() -> bool {
    false
}

fn payload_message(payload: &(dyn Any + Send)) -> String {
    let message = payload.downcast_ref::<&str>().copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("non-string panic payload");
    // String indexing panics include the input, which can be a private message.
    if message.contains("byte index")
        && (message.contains("char boundary") || message.contains("out of bounds"))
    {
        return message.split(" of `").next().unwrap_or(message).to_owned();
    }
    message.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A boundary returns the panic message and leaves no depth behind.
    #[test]
    fn recoverable_catches_and_restores_depth() {
        assert_eq!(recoverable(|| panic!("boom")), Err::<(), _>("boom".to_string()));
        assert_eq!(recoverable(|| 7), Ok(7));
        assert!(!recoverable_here(), "the depth is back to zero after the boundary");
    }

    #[test]
    fn redacts_string_out_of_bounds_and_char_boundary_panics() {
        let bad_oob = std::hint::black_box(99);
        let oob_msg = recoverable(|| &"top-secret-whisper"[..bad_oob])
            .expect_err("out-of-bounds str slice must panic");
        assert!(
            oob_msg.contains("out of bounds") && !oob_msg.contains("top-secret-whisper"),
            "out-of-bounds str panic leaked input: {oob_msg}"
        );

        let bad_char = std::hint::black_box(1);
        let char_msg = recoverable(|| &"étop-secret-whisper"[..bad_char])
            .expect_err("non-char-boundary str slice must panic");
        assert!(
            char_msg.contains("char boundary") && !char_msg.contains("top-secret-whisper"),
            "char-boundary str panic leaked input: {char_msg}"
        );
    }

    /// A panic outside every boundary aborts the process, and one inside a
    /// boundary does not. Checked in a child process: the abort would take
    /// this test binary down with it.
    #[test]
    fn panic_hook_aborts_only_outside_a_boundary() {
        match std::env::var("BEICHEN_FAULT_CHILD").as_deref() {
            Ok("outside") => {
                install_hook();
                panic!("no boundary");
            }
            Ok("inside") => {
                install_hook();
                let offset = std::hint::black_box(1);
                let r = recoverable(|| &"éprivate"[..offset]);
                let message = r.expect_err("the invalid boundary panics");
                assert!(message.contains("char boundary") && !message.contains("private"));
                assert!(take_panic_site().unwrap().contains("lib.rs:"));
                assert!(take_panic_site().is_none());
                return;
            }
            _ => {}
        }
        let exe = std::env::current_exe().expect("test binary path");
        let run = |mode: &str| {
            std::process::Command::new(&exe)
                .args(["--exact", "tests::panic_hook_aborts_only_outside_a_boundary", "--nocapture"])
                .env("BEICHEN_FAULT_CHILD", mode)
                .output()
                .expect("spawn child test")
        };
        let inside = run("inside");
        assert!(inside.status.success(), "a boundary keeps the process alive: {inside:?}");
        let outside = run("outside");
        assert!(!outside.status.success(), "a panic outside every boundary must abort");
        assert!(
            String::from_utf8_lossy(&outside.stderr).contains("no recovery boundary"),
            "the hook names why it aborted"
        );
    }
}
