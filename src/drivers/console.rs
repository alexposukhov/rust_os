//! Console = VGA text + serial output, PS/2 + serial input.
//! Output is mirrored to both so the OS is usable with `-serial stdio`,
//! `-nographic`, or the QEMU window.

use super::{ps2, serial, vga};
use core::fmt::{self, Write};

pub fn writeByte(byte: u8) {
    if byte == b'\n' {
        serial::writeByte(b'\r');
    }
    serial::writeByte(byte);
    vga::putByte(byte);
}

struct Console;

impl Write for Console {
    // `write_str` is the name mandated by core::fmt::Write.
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            writeByte(b);
        }
        Ok(())
    }
}

pub fn printFmt(args: fmt::Arguments) {
    let _ = Console.write_fmt(args);
}

pub fn clear() {
    for b in b"\x1b[2J\x1b[H" {
        serial::writeByte(*b);
    }
    vga::clear();
}

/// Non-blocking check for Ctrl-C, used by long-running script loops.
/// (Other serial bytes typed while a loop runs are discarded.)
pub fn interrupted() -> bool {
    if ps2::takeInterrupt() {
        return true;
    }
    serial::hasData() && serial::readByte() == 0x03
}

/// Blocks until a byte arrives from the PS/2 keyboard or the serial port.
/// While waiting it lets other tasks run, then sleeps until the next IRQ.
pub fn readByte() -> u8 {
    loop {
        if let Some(b) = ps2::popKey() {
            return b;
        }
        if serial::hasData() {
            let b = serial::readByte();
            return if b == b'\r' { b'\n' } else { b };
        }
        crate::process::yieldNow();
        crate::interrupts::waitForInterrupt();
    }
}
