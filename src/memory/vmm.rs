//! Virtual memory manager: 4-level page-table walker on top of the boot
//! identity map. Page-table frames are reachable at phys == virt, which keeps
//! the walker trivial. A 2 MiB boot page is split into 512 4 KiB pages the
//! first time a finer mapping is requested inside it.

use super::pmm;
use core::arch::asm;
use core::ptr::{read_volatile, write_volatile};

pub const PRESENT: u64 = 1;
pub const WRITABLE: u64 = 2;
const HUGE: u64 = 1 << 7;
const ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;
const HUGE_MASK: u64 = 0x000F_FFFF_FFE0_0000;

fn readCr3() -> u64 {
    let v: u64;
    // SAFETY: reading CR3 has no side effects.
    unsafe { asm!("mov {}, cr3", out(reg) v, options(nomem, nostack, preserves_flags)) }
    v
}

fn flushAll() {
    // SAFETY: reloading CR3 with its own value only flushes the TLB.
    unsafe { asm!("mov {0}, cr3", "mov cr3, {0}", out(reg) _, options(nostack)) }
}

fn flushPage(virt: usize) {
    // SAFETY: invlpg only invalidates a TLB entry.
    unsafe { asm!("invlpg [{}]", in(reg) virt, options(nostack, preserves_flags)) }
}

fn indices(virt: usize) -> [usize; 4] {
    [(virt >> 39) & 511, (virt >> 30) & 511, (virt >> 21) & 511, (virt >> 12) & 511]
}

/// Walks to the leaf PTE for `virt`, optionally creating/splitting tables.
fn walk(virt: usize, create: bool) -> Option<*mut u64> {
    let idx = indices(virt);
    let mut table = (readCr3() & ADDR_MASK) as *mut u64;
    for level in 0..3 {
        // SAFETY: `table` is a page-table frame reachable through the identity
        // map and `idx[level]` is < 512.
        unsafe {
            let entry = table.add(idx[level]);
            let e = read_volatile(entry);
            if e & PRESENT == 0 {
                if !create {
                    return None;
                }
                let frame = pmm::allocFrame()?;
                core::ptr::write_bytes(frame as *mut u8, 0, pmm::FRAME_SIZE);
                write_volatile(entry, frame as u64 | PRESENT | WRITABLE);
                table = frame as *mut u64;
            } else if e & HUGE != 0 {
                if level != 2 || !create {
                    return None;
                }
                let pt = pmm::allocFrame()?;
                let base = e & HUGE_MASK;
                let flags = e & 0xFFF & !HUGE;
                for i in 0..512u64 {
                    write_volatile((pt as *mut u64).add(i as usize), (base + i * 4096) | flags);
                }
                write_volatile(entry, pt as u64 | PRESENT | WRITABLE);
                flushAll();
                table = pt as *mut u64;
            } else {
                table = (e & ADDR_MASK) as *mut u64;
            }
        }
    }
    // SAFETY: table is the level-1 table, idx[3] < 512.
    Some(unsafe { table.add(idx[3]) })
}

pub fn mapPage(virt: usize, phys: usize, flags: u64) -> bool {
    match walk(virt, true) {
        Some(pte) => {
            // SAFETY: pte points into a live page table.
            unsafe { write_volatile(pte, (phys as u64 & ADDR_MASK) | flags | PRESENT) };
            flushPage(virt);
            true
        }
        None => false,
    }
}

pub fn unmapPage(virt: usize) -> bool {
    match walk(virt, false) {
        Some(pte) => {
            // SAFETY: pte points into a live page table.
            unsafe { write_volatile(pte, 0) };
            flushPage(virt);
            true
        }
        None => false,
    }
}

pub fn translate(virt: usize) -> Option<usize> {
    let idx = indices(virt);
    let mut table = (readCr3() & ADDR_MASK) as *mut u64;
    for level in 0..4 {
        // SAFETY: same invariants as in `walk`.
        let e = unsafe { read_volatile(table.add(idx[level])) };
        if e & PRESENT == 0 {
            return None;
        }
        if level == 2 && e & HUGE != 0 {
            return Some(((e & HUGE_MASK) as usize) + (virt & 0x1F_FFFF));
        }
        if level == 3 {
            return Some(((e & ADDR_MASK) as usize) + (virt & 0xFFF));
        }
        table = (e & ADDR_MASK) as *mut u64;
    }
    None
}
