//! Regression: SIGTERM must be caught via signalfd, not fatal (spec 02
//! fail-safe).
//!
//! Signal masks are per-thread: any thread that existed before
//! `Signals::new()` keeps SIGTERM at its default action and a process-wide
//! `kill -TERM <pid>` would be delivered to that thread and die the process
//! without our vBIOS restore (measured 2026-11-26: NVML/metrics threads
//! predated the block). The daemon fixes this by constructing `Signals`
//! before any other thread is spawned, so every thread inherits the
//! blocking mask.
//!
//! This test exercises the delivery path that guarantee rests on: SIGTERM
//! sent to a thread whose mask blocks it must be reported through the
//! signalfd, and the process must survive. (Rust 1.100's test harness runs
//! even a single test on a spawned thread whose main-thread sibling keeps
//! SIGTERM at default action, so a process-wide kill is always fatal here
//! and no longer testable — the daemon-side ordering is verified live in
//! the spec 02 acceptance run.)

use std::time::Duration;

#[test]
fn sigterm_caught_not_fatal() {
    let signals = fanctl::daemon::Signals::new();
    let worker = std::thread::spawn(|| std::thread::sleep(Duration::from_millis(500)));
    // Target this thread (masked for SIGTERM by Signals::new) — the
    // delivery the daemon relies on when all threads inherit the block.
    let tid = unsafe { libc::gettid() };
    unsafe {
        libc::tgkill(libc::getpid(), tid, libc::SIGTERM);
    }
    assert!(
        signals.wait(2000),
        "SIGTERM must be reported via signalfd, not kill the process"
    );
    worker.join().unwrap();
}
