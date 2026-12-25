//! Debug-build check that audio callbacks never allocate or free memory.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local!(static ACTIVE: Cell<bool> = const { Cell::new(false) });

/// Runs `f` as real-time code. With `Guard` installed, allocating inside it ends the program.
pub fn real_time<R>(f: impl FnOnce() -> R) -> R {
    let before = ACTIVE.replace(true);
    let result = f();
    ACTIVE.set(before);
    result
}

/// Install with `#[global_allocator]` in tests and debug builds.
pub struct Guard;

fn check() {
    // An allocator must not panic, so abort. Clear the flag first: printing may allocate.
    if ACTIVE.replace(false) {
        eprintln!("memory was allocated or freed in real-time audio code");
        std::process::abort();
    }
}

unsafe impl GlobalAlloc for Guard {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        check();
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        check();
        unsafe { System.dealloc(pointer, layout) }
    }
}
