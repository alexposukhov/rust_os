//! Memory subsystem: boot memory map -> physical frames -> paging -> heap.

pub mod heap;
pub mod pmm;
pub mod vmm;

use core::ptr::read_unaligned;

#[derive(Clone, Copy)]
pub struct Region {
    pub base: u64,
    pub len: u64,
}

const MAX_REGIONS: usize = 32;
const HEAP_BYTES: usize = 32 * 1024 * 1024;

extern "C" {
    /// Provided by linker.ld: first byte after the kernel image.
    static kernelEnd: u8;
}

pub fn alignUp(value: usize, align: usize) -> usize {
    (value + align - 1) & !(align - 1)
}

pub fn alignDown(value: usize, align: usize) -> usize {
    value & !(align - 1)
}

fn kernelEndAddress() -> usize {
    // SAFETY: only the address of the linker symbol is taken, never its value.
    unsafe { &kernelEnd as *const u8 as usize }
}

unsafe fn readThirtyTwo(addr: usize) -> u32 {
    read_unaligned(addr as *const u32)
}

unsafe fn readSixtyFour(addr: usize) -> u64 {
    read_unaligned(addr as *const u64)
}

/// Extracts usable RAM regions from a Multiboot v1 or v2 info structure.
fn collectRegions(magic: u32, info: usize, out: &mut [Region; MAX_REGIONS]) -> usize {
    let mut n = 0;
    // SAFETY: the bootloader guarantees `info` points at a valid, identity-mapped
    // structure for the matching magic; every read stays inside its stated length.
    unsafe {
        if magic == 0x2BAD_B002 && info != 0 {
            if readThirtyTwo(info) & (1 << 6) != 0 {
                let len = readThirtyTwo(info + 44) as usize;
                let addr = readThirtyTwo(info + 48) as usize;
                let mut off = 0;
                while off + 24 <= len && n < MAX_REGIONS {
                    let p = addr + off;
                    let size = readThirtyTwo(p) as usize;
                    if readThirtyTwo(p + 20) == 1 {
                        out[n] = Region { base: readSixtyFour(p + 4), len: readSixtyFour(p + 12) };
                        n += 1;
                    }
                    off += size + 4;
                }
            }
        } else if magic == 0x36D7_6289 && info != 0 {
            let total = readThirtyTwo(info) as usize;
            let mut p = info + 8;
            while p + 8 <= info + total {
                let kind = readThirtyTwo(p);
                let size = readThirtyTwo(p + 4) as usize;
                if kind == 0 || size < 8 {
                    break;
                }
                if kind == 6 {
                    let entrySize = readThirtyTwo(p + 8) as usize;
                    let mut e = p + 16;
                    while entrySize >= 20 && e + entrySize <= p + size && n < MAX_REGIONS {
                        if readThirtyTwo(e + 16) == 1 {
                            out[n] = Region { base: readSixtyFour(e), len: readSixtyFour(e + 8) };
                            n += 1;
                        }
                        e += entrySize;
                    }
                }
                p = alignUp(p + size, 8);
            }
        }
    }
    n
}

pub fn init(magic: u32, info: usize) {
    let mut regions = [Region { base: 0, len: 0 }; MAX_REGIONS];
    let mut n = collectRegions(magic, info, &mut regions);
    if n == 0 {
        println!("mem: no memory map from bootloader, assuming 16 MiB");
        regions[0] = Region { base: 0x10_0000, len: 15 * 1024 * 1024 };
        n = 1;
    }
    pmm::init(&regions[..n], kernelEndAddress());
    println!(
        "mem: {} KiB free in {} frames",
        pmm::freeFrames() * pmm::FRAME_SIZE / 1024,
        pmm::freeFrames()
    );
    if !heap::init(HEAP_BYTES) && !heap::init(HEAP_BYTES / 4) {
        println!("mem: ERROR cannot allocate kernel heap");
    }
    vmmSelfTest();
}

/// Boot-time check that map/translate/unmap work on a fresh canonical address.
fn vmmSelfTest() {
    let virt: usize = 0x0000_1000_0000_0000;
    let frame = match pmm::allocFrame() {
        Some(f) => f,
        None => {
            println!("vmm: self-test skipped (no frame)");
            return;
        }
    };
    let ok = vmm::mapPage(virt, frame, vmm::WRITABLE)
        && vmm::translate(virt) == Some(frame)
        && {
            // SAFETY: virt was just mapped writable to a frame we own.
            unsafe {
                core::ptr::write_volatile(virt as *mut u64, 0xC0FFEE);
                core::ptr::read_volatile(virt as *const u64) == 0xC0FFEE
            }
        };
    vmm::unmapPage(virt);
    pmm::freeFrame(frame);
    println!("vmm: self-test {}", if ok { "ok" } else { "FAILED" });
}
