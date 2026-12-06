//! Legacy (virtio 0.9.5) PCI transport over I/O ports, polled, one queue.
//!
//! Design decision: the legacy register layout lives in the I/O BAR and needs
//! no MMIO mapping, capability parsing or feature negotiation beyond a bitmask,
//! so it is the smallest correct transport. QEMU exposes it for
//! `virtio-9p-pci,disable-modern=on` (PCI id 1af4:1009). Requests are
//! synchronous: one descriptor chain in flight, completion detected by polling
//! the used ring (interrupts are suppressed). Memory is identity mapped, so a
//! heap/stack address is also the physical address the device must use.

use super::{pci, port};
use crate::interrupts;
use crate::memory::alignUp;
use alloc::vec;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

const VENDOR: u16 = 0x1AF4;
const REG_GUEST_FEATURES: u16 = 0x04;
const REG_QUEUE_PFN: u16 = 0x08;
const REG_QUEUE_SIZE: u16 = 0x0C;
const REG_QUEUE_SELECT: u16 = 0x0E;
const REG_QUEUE_NOTIFY: u16 = 0x10;
const REG_STATUS: u16 = 0x12;
const REG_ISR: u16 = 0x13;
/// Device-specific configuration starts here when MSI-X is off.
const REG_CONFIG: u16 = 0x14;
const STATUS_ACK: u8 = 1;
const STATUS_DRIVER: u8 = 2;
const STATUS_DRIVER_OK: u8 = 4;
const DESC_NEXT: u16 = 1;
const DESC_WRITE: u16 = 2;
/// Give up on a request after 5 seconds (timer runs at 100 Hz).
const TIMEOUT_TICKS: u64 = 500;

pub struct Device {
    base: u16,
    queueSize: usize,
    desc: usize,
    avail: usize,
    used: usize,
    lastUsed: u16,
    /// Owns the ring memory; never freed (the device keeps using it).
    backing: Vec<u8>,
}

impl Device {
    /// Finds the PCI device `1af4:deviceId`, resets it and sets up queue 0.
    pub fn open(deviceId: u16) -> Result<Device, &'static str> {
        let (bus, dev, func) = pci::findDevice(VENDOR, deviceId)
            .ok_or("no virtio-9p device (start QEMU with the -fsdev/-device options from run.sh)")?;
        let bar = pci::readConfig(bus, dev, func, 0x10);
        if bar & 1 == 0 {
            return Err("virtio device has no I/O BAR (use disable-modern=on)");
        }
        let base = (bar & 0xFFFC) as u16;
        // Enable I/O space + bus mastering (low 16 bits only: the upper half is
        // write-1-to-clear status).
        let cmd = pci::readConfig(bus, dev, func, 0x04);
        pci::writeConfig(bus, dev, func, 0x04, (cmd & 0xFFFF) | 0x5);

        port::outb(base + REG_STATUS, 0); // reset
        port::outb(base + REG_STATUS, STATUS_ACK);
        port::outb(base + REG_STATUS, STATUS_ACK | STATUS_DRIVER);
        let features = port::inl(base);
        port::outl(base + REG_GUEST_FEATURES, features & 1); // only VIRTIO_9P_MOUNT_TAG

        port::outw(base + REG_QUEUE_SELECT, 0);
        let q = port::inw(base + REG_QUEUE_SIZE) as usize;
        if q == 0 || q > 4096 {
            return Err("virtio queue unavailable");
        }
        // Legacy ring layout: descriptors, available ring, then the used ring
        // on the next 4 KiB boundary.
        let usedOffset = alignUp(16 * q + 6 + 2 * q, 4096);
        let total = usedOffset + 6 + 8 * q;
        let backing = vec![0u8; total + 4096];
        let start = alignUp(backing.as_ptr() as usize, 4096);
        // SAFETY: `start` lies inside `backing` (we over-allocated by 4 KiB);
        // writing avail.flags = 1 (VRING_AVAIL_F_NO_INTERRUPT) is in range.
        unsafe { write_volatile((start + 16 * q) as *mut u16, 1) };
        port::outl(base + REG_QUEUE_PFN, (start >> 12) as u32);
        port::outb(base + REG_STATUS, STATUS_ACK | STATUS_DRIVER | STATUS_DRIVER_OK);
        Ok(Device { base, queueSize: q, desc: start, avail: start + 16 * q, used: start + usedOffset, lastUsed: 0, backing })
    }

    /// Reads `len` bytes of device configuration space starting at `offset`.
    pub fn readConfig(&self, offset: u16, len: usize) -> Vec<u8> {
        (0..len).map(|i| port::inb(self.base + REG_CONFIG + offset + i as u16)).collect()
    }

    /// Sends `out` (device-readable) and lets the device fill `input`
    /// (device-writable). Returns the number of bytes the device wrote.
    pub fn request(&mut self, out: &[u8], input: &mut [u8]) -> Result<usize, &'static str> {
        let q = self.queueSize;
        // SAFETY: desc/avail/used point into `self.backing` (see `open`); entries
        // 0 and 1 and the ring slots are within the sizes computed there. The
        // buffers' addresses are physical because RAM is identity mapped.
        unsafe {
            let d = self.desc as *mut u8;
            write_volatile(d as *mut u64, out.as_ptr() as u64);
            write_volatile(d.add(8) as *mut u32, out.len() as u32);
            write_volatile(d.add(12) as *mut u16, DESC_NEXT);
            write_volatile(d.add(14) as *mut u16, 1);
            write_volatile(d.add(16) as *mut u64, input.as_mut_ptr() as u64);
            write_volatile(d.add(24) as *mut u32, input.len() as u32);
            write_volatile(d.add(28) as *mut u16, DESC_WRITE);
            write_volatile(d.add(30) as *mut u16, 0);
            let availIdx = (self.avail + 2) as *mut u16;
            let ring = (self.avail + 4) as *mut u16;
            let idx = read_volatile(availIdx);
            write_volatile(ring.add(idx as usize % q), 0); // chain head = descriptor 0
            fence(Ordering::SeqCst);
            write_volatile(availIdx, idx.wrapping_add(1));
            fence(Ordering::SeqCst);
        }
        port::outw(self.base + REG_QUEUE_NOTIFY, 0);
        let usedIdx = (self.used + 2) as *const u16;
        let began = interrupts::ticks();
        loop {
            // SAFETY: used.idx is inside the ring memory owned by `self.backing`.
            if unsafe { read_volatile(usedIdx) } != self.lastUsed {
                break;
            }
            if interrupts::ticks().wrapping_sub(began) > TIMEOUT_TICKS {
                return Err("9p request timed out");
            }
            core::hint::spin_loop();
        }
        fence(Ordering::SeqCst);
        let slot = (self.used + 4 + 8 * (self.lastUsed as usize % q)) as *const u32;
        // SAFETY: the used-ring slot is inside `self.backing`; element is {id: u32, len: u32}.
        let written = unsafe { read_volatile(slot.add(1)) } as usize;
        self.lastUsed = self.lastUsed.wrapping_add(1);
        let _ = port::inb(self.base + REG_ISR); // acknowledge
        let _ = &self.backing;
        Ok(written)
    }
}
