//! IDT construction and the Rust-side interrupt/exception dispatcher.

use super::pic;
use crate::drivers::ps2;
use crate::sync::Global;
use core::arch::asm;

#[derive(Clone, Copy)]
#[repr(C)]
struct IdtEntry {
    offLow: u16,
    selector: u16,
    ist: u8,
    attr: u8,
    offMid: u16,
    offHigh: u32,
    zero: u32,
}

const EMPTY: IdtEntry = IdtEntry { offLow: 0, selector: 0, ist: 0, attr: 0, offMid: 0, offHigh: 0, zero: 0 };

#[repr(C, packed)]
struct IdtPointer {
    limit: u16,
    base: u64,
}

static IDT: Global<[IdtEntry; 256]> = Global::new([EMPTY; 256]);

extern "C" {
    static isrTable: [u64; 48];
}

/// Register state pushed by `isrCommon` (field order = push order, reversed).
#[repr(C)]
pub struct TrapFrame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rbp: u64,
    pub rbx: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rax: u64,
    pub vector: u64,
    pub error: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

pub fn init() {
    let idt = IDT.get();
    for i in 0..48 {
        // SAFETY: isrTable has 48 entries emitted by stubs.rs.
        let handler = unsafe { isrTable[i] };
        idt[i] = IdtEntry {
            offLow: handler as u16,
            selector: 0x08, // boot GDT code segment
            ist: 0,
            attr: 0x8E, // present, ring 0, 64-bit interrupt gate
            offMid: (handler >> 16) as u16,
            offHigh: (handler >> 32) as u32,
            zero: 0,
        };
    }
    let pointer = IdtPointer {
        limit: (core::mem::size_of::<[IdtEntry; 256]>() - 1) as u16,
        base: idt.as_ptr() as u64,
    };
    // SAFETY: the IDT is a static that lives forever and `pointer` describes it.
    unsafe { asm!("lidt [{}]", in(reg) &pointer as *const IdtPointer, options(readonly, nostack, preserves_flags)) }
}

fn exceptionHandler(frame: &TrapFrame) -> ! {
    let cr2: u64;
    // SAFETY: reading CR2 has no side effects.
    unsafe { asm!("mov {}, cr2", out(reg) cr2, options(nomem, nostack, preserves_flags)) }
    println!(
        "\n*** CPU EXCEPTION vector={} error={:#x}\n    rip={:#x} cs={:#x} rflags={:#x} rsp={:#x} cr2={:#x}",
        frame.vector, frame.error, frame.rip, frame.cs, frame.rflags, frame.rsp, cr2
    );
    println!("*** system halted");
    super::halt()
}

#[no_mangle]
pub extern "C" fn interruptDispatch(frame: &mut TrapFrame) {
    let vector = frame.vector;
    match vector {
        0..=31 => exceptionHandler(frame),
        32 => {
            super::tick();
            pic::eoi(0);
        }
        33 | 44 => {
            ps2::handleIrq();
            pic::eoi((vector - 32) as u8);
        }
        34..=47 => pic::eoi((vector - 32) as u8),
        _ => {}
    }
}
