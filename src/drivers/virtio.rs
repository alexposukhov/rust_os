//! Legacy (virtio 0.9.5) PCI transport over I/O ports, polled.
//!
//! Design decision: the legacy register layout lives in the I/O BAR and needs
//! no MMIO mapping or capability parsing, so it is the smallest correct
//! transport. QEMU exposes it for `...-pci,disable-modern=on` devices (PCI ids
//! 1af4:1000 net, 1af4:1009 9p). Interrupts are suppressed; users poll the
//! used ring. Memory is identity mapped, so a heap address is also the
//! physical address the device must use.
//!
//! Layers: `Transport` (PCI + feature handshake) -> `Queue` (one virtqueue) ->
//! `Device` (convenience for 9p: one queue, synchronous request/reply).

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
pub const DESC_NEXT: u16 = 1;
pub const DESC_WRITE: u16 = 2;
/// Give up on a synchronous request after 5 seconds (timer runs at 100 Hz).
const TIMEOUT_TICKS: u64 = 500;

pub struct Transport {
    base: u16,
}

impl Transport {
    /// Finds PCI device `1af4:deviceId`, resets it and negotiates features:
    /// only bits in `accept` are enabled. Returns the transport and the
    /// features the device offered. Set up queues, then call `ready`.
    pub fn begin(deviceId: u16, accept: u32, notFound: &'static str) -> Result<(Transport, u32), &'static str> {
        let (bus, dev, func) = pci::findDevice(VENDOR, deviceId).ok_or(notFound)?;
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
        let offered = port::inl(base);
        port::outl(base + REG_GUEST_FEATURES, offered & accept);
        Ok((Transport { base }, offered))
    }

    /// Tells the device the driver is ready (after all queues are set up).
    pub fn ready(&self) {
        port::outb(self.base + REG_STATUS, STATUS_ACK | STATUS_DRIVER | STATUS_DRIVER_OK);
    }

    /// Reads `len` bytes of device configuration space starting at `offset`.
    pub fn readConfig(&self, offset: u16, len: usize) -> Vec<u8> {
        (0..len).map(|i| port::inb(self.base + REG_CONFIG + offset + i as u16)).collect()
    }
}

/// One split virtqueue (descriptor table, available ring, used ring).
pub struct Queue {
    base: u16,
    index: u16,
    size: usize,
    desc: usize,
    avail: usize,
    used: usize,
    lastUsed: u16,
    /// Owns the ring memory; never freed (the device keeps using it).
    backing: Vec<u8>,
}

impl Queue {
    pub fn setup(t: &Transport, index: u16) -> Result<Queue, &'static str> {
        port::outw(t.base + REG_QUEUE_SELECT, index);
        let q = port::inw(t.base + REG_QUEUE_SIZE) as usize;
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
        port::outw(t.base + REG_QUEUE_SELECT, index);
        port::outl(t.base + REG_QUEUE_PFN, (start >> 12) as u32);
        Ok(Queue { base: t.base, index, size: q, desc: start, avail: start + 16 * q, used: start + usedOffset, lastUsed: 0, backing })
    }

    pub fn size(&self) -> usize {
        self.size
    }

    /// Fills descriptor `i`: `addr` must be a physical (= identity-mapped) address.
    pub fn setDesc(&mut self, i: usize, addr: usize, len: usize, flags: u16, next: u16) {
        if i >= self.size {
            return; // callers only use small fixed indices; never write outside the table
        }
        // SAFETY: descriptor `i` is inside the table in `self.backing` (checked above).
        unsafe {
            let d = (self.desc + 16 * i) as *mut u8;
            write_volatile(d as *mut u64, addr as u64);
            write_volatile(d.add(8) as *mut u32, len as u32);
            write_volatile(d.add(12) as *mut u16, flags);
            write_volatile(d.add(14) as *mut u16, next);
        }
    }

    /// Makes the chain starting at descriptor `head` available to the device.
    pub fn pushAvail(&mut self, head: u16) {
        // SAFETY: avail ring header/slots are inside `self.backing`.
        unsafe {
            let availIdx = (self.avail + 2) as *mut u16;
            let ring = (self.avail + 4) as *mut u16;
            let idx = read_volatile(availIdx);
            write_volatile(ring.add(idx as usize % self.size), head);
            fence(Ordering::SeqCst);
            write_volatile(availIdx, idx.wrapping_add(1));
            fence(Ordering::SeqCst);
        }
    }

    pub fn notify(&self) {
        port::outw(self.base + REG_QUEUE_NOTIFY, self.index);
    }

    /// Takes one completed chain: (head descriptor id, bytes the device wrote).
    pub fn popUsed(&mut self) -> Option<(u32, u32)> {
        // SAFETY: used ring header/slots are inside `self.backing`; elements are {id: u32, len: u32}.
        unsafe {
            let usedIdx = (self.used + 2) as *const u16;
            if read_volatile(usedIdx) == self.lastUsed {
                return None;
            }
            fence(Ordering::SeqCst);
            let slot = (self.used + 4 + 8 * (self.lastUsed as usize % self.size)) as *const u32;
            let id = read_volatile(slot);
            let len = read_volatile(slot.add(1));
            self.lastUsed = self.lastUsed.wrapping_add(1);
            let _ = port::inb(self.base + REG_ISR); // acknowledge
            let _ = &self.backing;
            Some((id, len))
        }
    }
}

/// Single-queue device with synchronous request/reply (used by 9p).
pub struct Device {
    transport: Transport,
    queue: Queue,
}

impl Device {
    pub fn open(deviceId: u16) -> Result<Device, &'static str> {
        let (transport, offered) =
            Transport::begin(deviceId, 1, "no virtio-9p device (start QEMU with the -fsdev/-device options from run.sh)")?;
        let _ = offered;
        let queue = Queue::setup(&transport, 0)?;
        transport.ready();
        Ok(Device { transport, queue })
    }

    pub fn readConfig(&self, offset: u16, len: usize) -> Vec<u8> {
        self.transport.readConfig(offset, len)
    }

    /// Sends `out` (device-readable) and lets the device fill `input`
    /// (device-writable). Returns the number of bytes the device wrote.
    pub fn request(&mut self, out: &[u8], input: &mut [u8]) -> Result<usize, &'static str> {
        self.queue.setDesc(0, out.as_ptr() as usize, out.len(), DESC_NEXT, 1);
        self.queue.setDesc(1, input.as_mut_ptr() as usize, input.len(), DESC_WRITE, 0);
        self.queue.pushAvail(0);
        self.queue.notify();
        let began = interrupts::ticks();
        loop {
            if let Some((_, written)) = self.queue.popUsed() {
                return Ok(written as usize);
            }
            if interrupts::ticks().wrapping_sub(began) > TIMEOUT_TICKS {
                return Err("9p request timed out");
            }
            core::hint::spin_loop();
        }
    }
}
