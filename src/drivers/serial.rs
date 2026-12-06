//! COM1 16550 UART driver (polled, 115200 8N1).

use super::port::{inb, outb};

const COM1: u16 = 0x3F8;

pub fn init() {
    outb(COM1 + 1, 0x00); // no UART interrupts, we poll
    outb(COM1 + 3, 0x80); // DLAB on
    outb(COM1, 0x01); // divisor 1 => 115200 baud
    outb(COM1 + 1, 0x00);
    outb(COM1 + 3, 0x03); // 8 bits, no parity, one stop bit
    outb(COM1 + 2, 0xC7); // enable FIFO
    outb(COM1 + 4, 0x0B); // DTR, RTS, OUT2
}

/// Writes one byte; gives up after a bounded spin so a dead port never hangs the kernel.
pub fn writeByte(byte: u8) {
    let mut spin = 0u32;
    while inb(COM1 + 5) & 0x20 == 0 {
        spin += 1;
        if spin > 200_000 {
            return;
        }
    }
    outb(COM1, byte);
}

pub fn hasData() -> bool {
    inb(COM1 + 5) & 0x01 != 0
}

pub fn readByte() -> u8 {
    inb(COM1)
}
