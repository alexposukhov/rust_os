//! Physical memory manager: one bit per 4 KiB frame (1 = used).
//! Design decision: a flat bitmap covering the first 1 GiB is tiny (32 KiB),
//! needs no allocation itself, and makes contiguous allocation a linear scan.

use super::{alignDown, alignUp, Region};
use crate::sync::Global;

pub const FRAME_SIZE: usize = 4096;
const MAX_FRAMES: usize = 262_144; // 1 GiB
const WORDS: usize = MAX_FRAMES / 64;

struct Pmm {
    bits: [u64; WORDS],
    free: usize,
    total: usize,
}

static PMM: Global<Pmm> = Global::new(Pmm { bits: [0; WORDS], free: 0, total: 0 });

fn isUsed(p: &Pmm, frame: usize) -> bool {
    p.bits[frame / 64] & (1 << (frame % 64)) != 0
}

pub fn init(regions: &[Region], reservedEnd: usize) {
    let p = PMM.get();
    for w in p.bits.iter_mut() {
        *w = !0;
    }
    p.free = 0;
    let limit = MAX_FRAMES * FRAME_SIZE;
    // Never hand out low memory (BIOS/VGA/boot structures) or the kernel image.
    let floor = alignUp(reservedEnd, FRAME_SIZE).max(0x10_0000);
    for r in regions {
        let start = alignUp(r.base as usize, FRAME_SIZE).max(floor);
        let end = alignDown(r.base.saturating_add(r.len) as usize, FRAME_SIZE).min(limit);
        let mut addr = start;
        while addr < end {
            let f = addr / FRAME_SIZE;
            p.bits[f / 64] &= !(1 << (f % 64));
            p.free += 1;
            addr += FRAME_SIZE;
        }
    }
    p.total = p.free;
}

/// Returns the physical address of a free frame (contents unspecified).
pub fn allocFrame() -> Option<usize> {
    let p = PMM.get();
    for (i, w) in p.bits.iter_mut().enumerate() {
        if *w != !0 {
            let b = (!*w).trailing_zeros() as usize;
            *w |= 1 << b;
            p.free -= 1;
            return Some((i * 64 + b) * FRAME_SIZE);
        }
    }
    None
}

/// Allocates `count` physically contiguous frames.
pub fn allocContiguous(count: usize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let p = PMM.get();
    let mut run = 0;
    for f in 0..MAX_FRAMES {
        if isUsed(p, f) {
            run = 0;
            continue;
        }
        run += 1;
        if run == count {
            let first = f + 1 - count;
            for k in first..=f {
                p.bits[k / 64] |= 1 << (k % 64);
            }
            p.free -= count;
            return Some(first * FRAME_SIZE);
        }
    }
    None
}

pub fn freeFrame(addr: usize) {
    let f = addr / FRAME_SIZE;
    let p = PMM.get();
    if f < MAX_FRAMES && isUsed(p, f) {
        p.bits[f / 64] &= !(1 << (f % 64));
        p.free += 1;
    }
}

pub fn freeFrames() -> usize {
    PMM.get().free
}

pub fn totalFrames() -> usize {
    PMM.get().total
}
