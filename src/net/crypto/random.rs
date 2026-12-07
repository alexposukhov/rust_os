//! Random bytes for nonces and ephemeral keys (kernel-specific: uses the CPU
//! and the tick counter, so it is not part of the host-side crypto tests).
//!
//! Design decision: hardware RDRAND when CPUID reports it. QEMU's default CPU
//! model has no RDRAND, so the fallback hashes the time stamp counter, the
//! timer tick and a running counter into a pool. That is weaker than a real
//! entropy source (a local observer who knows the boot time could narrow it
//! down) and is documented as a limitation in the README.

use super::sha256::Sha256;
use crate::interrupts;
use crate::sync::Global;

static POOL: Global<[u8; 32]> = Global::new([0; 32]);
static COUNTER: Global<u64> = Global::new(0);

fn rdrand() -> Option<u64> {
    // CPUID leaf 1 exists on every x86_64 CPU; bit 30 of ECX is RDRAND support.
    let has = core::arch::x86_64::__cpuid(1).ecx & (1 << 30) != 0;
    if !has {
        return None;
    }
    for _ in 0..10 {
        let value: u64;
        let ok: u8;
        // SAFETY: RDRAND is supported (checked above); it only writes the two outputs.
        unsafe {
            core::arch::asm!("rdrand {v}", "setc {ok}", v = out(reg) value, ok = out(reg_byte) ok, options(nomem, nostack));
        }
        if ok != 0 {
            return Some(value);
        }
    }
    None
}

/// Fills `out` with unpredictable bytes (see the module note about entropy quality).
pub fn fill(out: &mut [u8]) {
    for chunk in out.chunks_mut(32) {
        let pool = POOL.get();
        let counter = COUNTER.get();
        *counter += 1;
        let mut h = Sha256::new();
        h.update(&pool[..]);
        h.update(&counter.to_le_bytes());
        // SAFETY: RDTSC has no side effects and is always available on x86_64.
        #[allow(unused_unsafe)]
        let tsc = unsafe { core::arch::x86_64::_rdtsc() };
        h.update(&tsc.to_le_bytes());
        h.update(&interrupts::ticks().to_le_bytes());
        if let Some(r) = rdrand() {
            h.update(&r.to_le_bytes());
        }
        let digest = h.finish();
        *pool = digest;
        chunk.copy_from_slice(&digest[..chunk.len()]);
    }
}
