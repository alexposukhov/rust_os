//! Interrupt subsystem: IDT, 8259 PIC, PIT timer.
//! Design decision: PIC (not APIC) - it is all QEMU's default machine needs
//! on a single CPU; the dispatch layer is vector-based so an APIC could be
//! slotted in later.

pub mod idt;
pub mod pic;
pub mod pit;
mod stubs;

use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

static TICKS: AtomicU64 = AtomicU64::new(0);

/// Timer frequency in Hz.
pub const TICK_HZ: u64 = 100;

pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

pub(crate) fn tick() {
    TICKS.fetch_add(1, Ordering::Relaxed);
}

/// Disables interrupts; returns whether they were enabled before.
pub fn disable() -> bool {
    let flags: u64;
    // SAFETY: reads RFLAGS via the stack and clears IF.
    unsafe { asm!("pushfq", "pop {}", "cli", out(reg) flags) }
    flags & 0x200 != 0
}

pub fn restore(wasEnabled: bool) {
    if wasEnabled {
        enable();
    }
}

pub fn enable() {
    // SAFETY: sets IF; handlers are installed before this is first called.
    unsafe { asm!("sti", options(nomem, nostack)) }
}

/// Atomically enables interrupts and halts until the next one.
pub fn waitForInterrupt() {
    // SAFETY: `sti; hlt` is the race-free idle idiom.
    unsafe { asm!("sti", "hlt", options(nomem, nostack)) }
}

pub fn halt() -> ! {
    loop {
        // SAFETY: stops the CPU for good.
        unsafe { asm!("cli", "hlt", options(nomem, nostack)) }
    }
}

pub fn init() {
    idt::init();
    pic::init();
    pit::init(TICK_HZ as u32);
}
