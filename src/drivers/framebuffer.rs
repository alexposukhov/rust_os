//! Linear framebuffer driver for QEMU's Bochs/"std" VGA (BGA, PCI 1234:1111).
//! We program the BGA registers for a 32-bpp mode and take the framebuffer
//! address from PCI BAR0. It lies below 4 GiB, so the boot identity map covers it.

use super::{pci, port};
use crate::sync::Global;
use core::ptr;

const INDEX_PORT: u16 = 0x01CE;
const DATA_PORT: u16 = 0x01CF;

struct Info {
    base: usize,
    width: usize,
    height: usize,
}

static FB: Global<Option<Info>> = Global::new(None);

fn bgaWrite(index: u16, value: u16) {
    port::outw(INDEX_PORT, index);
    port::outw(DATA_PORT, value);
}

fn bgaRead(index: u16) -> u16 {
    port::outw(INDEX_PORT, index);
    port::inw(DATA_PORT)
}

/// Switches to `width`x`height` 32-bpp graphics. Returns the mode the card
/// actually accepted (read back from its registers), or None if unavailable.
pub fn init(width: usize, height: usize) -> Option<(usize, usize)> {
    let id = bgaRead(0);
    if !(0xB0C0..=0xB0CF).contains(&id) {
        return None;
    }
    let (bus, dev, func) = pci::findDevice(0x1234, 0x1111)?;
    let bar = pci::readConfig(bus, dev, func, 0x10) & !0xF;
    if bar == 0 {
        return None;
    }
    let command = pci::readConfig(bus, dev, func, 0x04);
    pci::writeConfig(bus, dev, func, 0x04, command | 0x02); // memory space enable

    bgaWrite(4, 0x00); // disable while reprogramming
    bgaWrite(1, width as u16);
    bgaWrite(2, height as u16);
    bgaWrite(3, 32);
    bgaWrite(4, 0x41); // enabled + linear framebuffer
    // Trust the card, not the request: it may clamp or reject a mode.
    let (actualW, actualH) = (bgaRead(1) as usize, bgaRead(2) as usize);
    *FB.get() = Some(Info { base: bar as usize, width: actualW, height: actualH });
    Some((actualW, actualH))
}

/// Copies a full `width*height` XRGB image to the screen.
pub fn blit(src: &[u32]) {
    if let Some(info) = FB.get().as_ref() {
        let count = (info.width * info.height).min(src.len());
        // SAFETY: base points at the BGA linear framebuffer (width*height*4
        // bytes, identity mapped); count never exceeds that.
        unsafe { ptr::copy_nonoverlapping(src.as_ptr(), info.base as *mut u32, count) }
    }
}

/// Leaves graphics mode; the VGA text buffer content becomes visible again.
pub fn shutdown() {
    if FB.get().is_some() {
        bgaWrite(4, 0x00);
        *FB.get() = None;
    }
}
