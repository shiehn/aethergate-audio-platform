//! A panic in `process` under runecraft-rt's allocation guard: with [`aethergate::runner::install_realtime_panic_hook`]
//! the unwind reaches the runner's catch, the stream is poisoned and the process lives. Without it (the mutant), the
//! panic's own allocations inside the realtime scope trip the guard, which ends this test binary. A panic with a
//! formatted message (and std's own, such as an index out of bounds) is caught the same way: runecraft-rt's guard lets
//! a panicking thread allocate, so the message built before any hook runs no longer ends the process.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use aethergate::{Direction, FakeHost, Granted, Io, OpenRequest, Process};

#[global_allocator]
static GUARD: runecraft_rt::alloc_guard::GuardedAlloc = runecraft_rt::alloc_guard::GuardedAlloc;

/// Panics on its second call: with a fixed message, a formatted one, or std's own (an index out of bounds).
struct Panics(Arc<AtomicU64>, Kind);
#[derive(Clone, Copy)]
enum Kind {
    Fixed,
    Formatted,
    OutOfBounds,
}
impl Process for Panics {
    fn prepare(&mut self, _: &Granted) {}
    fn process(&mut self, io: &mut Io<'_>) {
        let n = self.0.fetch_add(1, Ordering::SeqCst);
        if n == 1 {
            match self.1 {
                Kind::Fixed => panic!("a panic in the callback"),
                Kind::Formatted => panic!("a panic in the callback on call {n}"),
                Kind::OutOfBounds => {
                    let i = std::hint::black_box(io.output.len());
                    io.output[i] = 1.0;
                }
            }
        }
        io.output.fill(0.5);
    }
}

#[test]
fn a_panic_in_process_under_the_guard_poisons_the_stream() {
    for kind in [Kind::Fixed, Kind::Formatted, Kind::OutOfBounds] {
        poisons(kind);
    }
}

fn poisons(kind: Kind) {
    aethergate::runner::install_realtime_panic_hook();
    // The device thread is primed before its first callback, as a backend's priming call does: its thread-locals
    // are touched outside the realtime scope.
    runecraft_rt::alloc_guard::prime_thread();
    let calls = Arc::new(AtomicU64::new(0));
    let host = FakeHost::default();
    let (s, mut d) = host
        .open_manual(
            &OpenRequest::new(Direction::Output),
            Box::new(Panics(calls.clone(), kind)),
        )
        .unwrap();
    assert!(d.tick(256, &[]).iter().all(|x| *x == 0.5));
    assert!(
        d.tick(256, &[]).iter().all(|x| *x == 0.0),
        "the panicking call plays silence"
    );
    assert!(
        d.tick(256, &[]).iter().all(|x| *x == 0.0),
        "and the stream stays poisoned"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2, "process is not re-entered");
    assert_eq!(s.counters().panics.load(Ordering::Relaxed), 1);
}
