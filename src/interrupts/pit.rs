//! 8253/8254 PIT channel 0 as the system tick source.

use crate::drivers::port::outb;

pub fn init(hz: u32) {
    let divisor = (1_193_182 / hz) as u16;
    outb(0x43, 0x36); // channel 0, lobyte/hibyte, rate generator
    outb(0x40, (divisor & 0xFF) as u8);
    outb(0x40, (divisor >> 8) as u8);
}
