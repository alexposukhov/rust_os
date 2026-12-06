//! Minimal global-state cell for a single-core kernel.

use core::cell::UnsafeCell;

/// Interior-mutable static. Design decision: the kernel is single core and
/// scheduling is cooperative, so the only concurrency is interrupt handlers.
/// Rule: state touched from an IRQ handler is only touched elsewhere with
/// interrupts disabled; IRQ handlers never allocate.
pub struct Global<T>(UnsafeCell<T>);

// SAFETY: single core; see the access rule above.
unsafe impl<T> Sync for Global<T> {}

impl<T> Global<T> {
    pub const fn new(value: T) -> Self {
        Global(UnsafeCell::new(value))
    }

    /// Returns a mutable reference. Callers must not keep two references
    /// alive at the same time.
    pub fn get(&self) -> &mut T {
        // SAFETY: exclusivity is the caller's contract (single core, rule above).
        unsafe { &mut *self.0.get() }
    }
}
