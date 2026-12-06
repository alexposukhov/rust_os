//! RustOS - a minimal freestanding x86_64 kernel for QEMU.
//! No external crates: only `core` and `alloc` from the Rust sysroot.
//!
//! Naming: functions are camelCase (letters only) per the repo CLAUDE.md, so
//! the snake_case lint is disabled. Trait-mandated names (`write_str`,
//! `alloc`, `dealloc`) are the only exceptions.

#![no_std]
#![no_main]
#![allow(non_snake_case, dead_code)]

extern crate alloc;

// Console macros are defined before the modules so every module sees them.
macro_rules! print {
    ($($arg:tt)*) => { $crate::drivers::console::printFmt(format_args!($($arg)*)) };
}

macro_rules! println {
    () => { print!("\n") };
    ($($arg:tt)*) => { print!("{}\n", format_args!($($arg)*)) };
}

mod boot;
mod commander;
mod drivers;
mod editor;
mod fs;
mod interrupts;
mod memory;
mod net;
mod process;
mod runtime;
mod rush;
mod shell;
mod sync;
mod tui;
mod ui;

use core::panic::PanicInfo;

/// Software version from git (see build.rs): BRANCH_TAG, or BRANCH_TAG_HASH
/// when there are commits on top of the latest tag.
pub const VERSION: &str = env!("RUSTOS_VERSION");

/// Entered from boot/mod.rs in 64-bit mode with the Multiboot magic and info pointer.
#[no_mangle]
pub extern "C" fn kernelMain(magic: u32, info: usize) -> ! {
    drivers::serial::init();
    drivers::vga::init();
    println!("RustOS {} booting (multiboot magic {:#x})", VERSION, magic);

    memory::init(magic, info);
    fs::init();
    interrupts::init();
    drivers::ps2::init();
    process::init();
    net::init();
    interrupts::enable();
    println!("boot: interrupts on, timer {} Hz", interrupts::TICK_HZ);

    shell::run()
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    println!("\n*** KERNEL PANIC: {}", info);
    interrupts::halt()
}
