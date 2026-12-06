//! Kernel heap: address-sorted free list, first fit, coalescing on free.
//! Backs the `alloc` crate (Vec/String/Box) from the Rust sysroot.
//! Never call it from an interrupt handler (not reentrant by design).

use super::{alignUp, pmm};
use crate::sync::Global;
use core::alloc::{GlobalAlloc, Layout};
use core::ptr;

const MIN_BLOCK: usize = 16;

#[repr(C)]
struct FreeNode {
    size: usize,
    next: *mut FreeNode,
}

struct Heap {
    head: *mut FreeNode,
    total: usize,
    used: usize,
}

static HEAP: Global<Heap> = Global::new(Heap { head: ptr::null_mut(), total: 0, used: 0 });

/// Inserts a block into the sorted free list, merging with neighbours.
unsafe fn insertFree(addr: usize, size: usize) {
    let heap = HEAP.get();
    let mut prev: *mut FreeNode = ptr::null_mut();
    let mut cur = heap.head;
    while !cur.is_null() && (cur as usize) < addr {
        prev = cur;
        cur = (*cur).next;
    }
    let node = addr as *mut FreeNode;
    (*node).size = size;
    (*node).next = cur;
    if prev.is_null() {
        heap.head = node;
    } else {
        (*prev).next = node;
    }
    if !cur.is_null() && addr + size == cur as usize {
        (*node).size += (*cur).size;
        (*node).next = (*cur).next;
    }
    if !prev.is_null() && prev as usize + (*prev).size == addr {
        (*prev).size += (*node).size;
        (*prev).next = (*node).next;
    }
}

fn adjust(layout: Layout) -> (usize, usize) {
    (alignUp(layout.size().max(MIN_BLOCK), MIN_BLOCK), layout.align().max(MIN_BLOCK))
}

pub struct KernelAllocator;

unsafe impl GlobalAlloc for KernelAllocator {
    // `alloc`/`dealloc` are the names mandated by GlobalAlloc.
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let (size, align) = adjust(layout);
        let heap = HEAP.get();
        let mut prev: *mut FreeNode = ptr::null_mut();
        let mut cur = heap.head;
        while !cur.is_null() {
            let nodeStart = cur as usize;
            let nodeEnd = nodeStart + (*cur).size;
            let start = alignUp(nodeStart, align);
            if start + size <= nodeEnd {
                let next = (*cur).next;
                if prev.is_null() {
                    heap.head = next;
                } else {
                    (*prev).next = next;
                }
                // All sizes/addresses are multiples of MIN_BLOCK, so leftovers
                // are either zero or large enough to hold a FreeNode.
                if start > nodeStart {
                    insertFree(nodeStart, start - nodeStart);
                }
                if nodeEnd > start + size {
                    insertFree(start + size, nodeEnd - (start + size));
                }
                heap.used += size;
                return start as *mut u8;
            }
            prev = cur;
            cur = (*cur).next;
        }
        ptr::null_mut()
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        let (size, _) = adjust(layout);
        HEAP.get().used -= size;
        insertFree(p as usize, size);
    }
}

#[global_allocator]
static ALLOCATOR: KernelAllocator = KernelAllocator;

/// Carves `bytes` of contiguous physical frames out of the PMM as the heap.
pub fn init(bytes: usize) -> bool {
    let frames = bytes / pmm::FRAME_SIZE;
    match pmm::allocContiguous(frames) {
        Some(base) => {
            // SAFETY: the region was just reserved from the PMM, is identity
            // mapped, and is exclusively owned by the heap from now on.
            unsafe { insertFree(base, frames * pmm::FRAME_SIZE) };
            HEAP.get().total += frames * pmm::FRAME_SIZE;
            true
        }
        None => false,
    }
}

pub fn totalBytes() -> usize {
    HEAP.get().total
}

pub fn usedBytes() -> usize {
    HEAP.get().used
}
