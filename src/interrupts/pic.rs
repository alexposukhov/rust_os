//! 8259 PIC: remap IRQ0-15 to vectors 32-47 (away from CPU exceptions).

use crate::drivers::port::outb;

const MASTER_CMD: u16 = 0x20;
const MASTER_DATA: u16 = 0x21;
const SLAVE_CMD: u16 = 0xA0;
const SLAVE_DATA: u16 = 0xA1;

pub fn init() {
    outb(MASTER_CMD, 0x11);
    outb(SLAVE_CMD, 0x11);
    outb(MASTER_DATA, 0x20); // master vector offset
    outb(SLAVE_DATA, 0x28); // slave vector offset
    outb(MASTER_DATA, 0x04); // slave on IRQ2
    outb(SLAVE_DATA, 0x02);
    outb(MASTER_DATA, 0x01); // 8086 mode
    outb(SLAVE_DATA, 0x01);
    outb(MASTER_DATA, 0xF8); // unmask IRQ0 (timer), IRQ1 (keyboard), IRQ2 (cascade)
    outb(SLAVE_DATA, 0xEF); // unmask IRQ12 (mouse)
}

pub fn eoi(irq: u8) {
    if irq >= 8 {
        outb(SLAVE_CMD, 0x20);
    }
    outb(MASTER_CMD, 0x20);
}
