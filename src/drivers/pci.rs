//! Legacy PCI configuration access (ports 0xCF8/0xCFC).

use super::port::{inl, outl};

fn address(bus: u8, dev: u8, func: u8, offset: u8) -> u32 {
    0x8000_0000 | ((bus as u32) << 16) | ((dev as u32) << 11) | ((func as u32) << 8) | (offset as u32 & 0xFC)
}

pub fn readConfig(bus: u8, dev: u8, func: u8, offset: u8) -> u32 {
    outl(0xCF8, address(bus, dev, func, offset));
    inl(0xCFC)
}

pub fn writeConfig(bus: u8, dev: u8, func: u8, offset: u8, value: u32) {
    outl(0xCF8, address(bus, dev, func, offset));
    outl(0xCFC, value);
}

/// Finds the first function-0 device with the given ids on buses 0..8.
pub fn findDevice(vendor: u16, device: u16) -> Option<(u8, u8, u8)> {
    for bus in 0..8u8 {
        for dev in 0..32u8 {
            let id = readConfig(bus, dev, 0, 0);
            if id & 0xFFFF == vendor as u32 && id >> 16 == device as u32 {
                return Some((bus, dev, 0));
            }
        }
    }
    None
}
