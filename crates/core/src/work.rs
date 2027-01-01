//! Counts work for the tests that check how it grows with the input: a count
//! is the same on a loaded machine, a time is not. Compiled for tests only.

use std::cell::Cell;

thread_local! {
    static DONE: Cell<u64> = const { Cell::new(0) };
}

/// One step of a counted loop.
pub(crate) fn tick() {
    DONE.with(|d| d.set(d.get() + 1));
}

/// 16 times the size may take at most 20 times the steps (work that grows
/// with the square takes 256). `run` does the work for a size.
pub(crate) fn assert_grows_with_size(run: impl Fn(usize), size: usize) {
    let count = |n: usize| {
        DONE.with(|d| d.set(0));
        run(n);
        DONE.with(Cell::get)
    };
    let (a, b) = (count(size), count(size * 16));
    assert!(a >= size as u64, "only {a} steps counted for {size}");
    assert!(b <= a * 20, "{a} steps, then {b}");
}
