//! virtio-net (legacy PCI, PCI id 1af4:1000): raw Ethernet frames in and out.
//!
//! Queue 0 receives, queue 1 transmits. No offloads are negotiated (only the
//! MAC feature), so every frame is preceded by the plain 10-byte
//! `virtio_net_hdr`, which we send as zeros and strip on receive.
//! Design decision: receive buffers are preposted once and recycled; transmit
//! is synchronous (one buffer, wait for the device to hand it back).

use super::virtio::{Queue, Transport, DESC_WRITE};
use crate::interrupts;
use alloc::vec;
use alloc::vec::Vec;

const NET_DEVICE_ID: u16 = 0x1000;
const FEATURE_MAC: u32 = 1 << 5;
const HDR_LEN: usize = 10;
const BUF_LEN: usize = 2048;
const RX_BUFFERS: usize = 16;
const TX_TIMEOUT_TICKS: u64 = 100;

pub struct NetDevice {
    rx: Queue,
    tx: Queue,
    mac: [u8; 6],
    rxBufs: Vec<Vec<u8>>,
    txBuf: Vec<u8>,
}

impl NetDevice {
    pub fn open() -> Result<NetDevice, &'static str> {
        let (transport, offered) = Transport::begin(
            NET_DEVICE_ID,
            FEATURE_MAC,
            "no virtio-net device (start QEMU with the -netdev/-device options from run.sh)",
        )?;
        if offered & FEATURE_MAC == 0 {
            return Err("virtio-net device offers no MAC address");
        }
        let cfg = transport.readConfig(0, 6);
        let mut mac = [0u8; 6];
        mac.copy_from_slice(&cfg);
        let mut rx = Queue::setup(&transport, 0)?;
        let tx = Queue::setup(&transport, 1)?;
        let count = RX_BUFFERS.min(rx.size());
        let mut rxBufs = Vec::new();
        for i in 0..count {
            let buf = vec![0u8; BUF_LEN];
            rx.setDesc(i, buf.as_ptr() as usize, BUF_LEN, DESC_WRITE, 0);
            rx.pushAvail(i as u16);
            rxBufs.push(buf);
        }
        transport.ready();
        rx.notify();
        Ok(NetDevice { rx, tx, mac, rxBufs, txBuf: vec![0u8; BUF_LEN] })
    }

    pub fn mac(&self) -> [u8; 6] {
        self.mac
    }

    /// Transmits one Ethernet frame (without CRC) and waits until the device is done.
    pub fn send(&mut self, frame: &[u8]) -> Result<(), &'static str> {
        if frame.len() + HDR_LEN > BUF_LEN {
            return Err("frame too large");
        }
        self.txBuf[..HDR_LEN].fill(0);
        self.txBuf[HDR_LEN..HDR_LEN + frame.len()].copy_from_slice(frame);
        self.tx.setDesc(0, self.txBuf.as_ptr() as usize, HDR_LEN + frame.len(), 0, 0);
        self.tx.pushAvail(0);
        self.tx.notify();
        let began = interrupts::ticks();
        loop {
            if self.tx.popUsed().is_some() {
                return Ok(());
            }
            if interrupts::ticks().wrapping_sub(began) > TX_TIMEOUT_TICKS {
                return Err("network transmit timed out");
            }
            core::hint::spin_loop();
        }
    }

    /// Returns the next received frame (virtio header stripped), if any.
    pub fn receive(&mut self) -> Option<Vec<u8>> {
        let (id, len) = self.rx.popUsed()?;
        let id = id as usize;
        let len = len as usize;
        let frame = if id < self.rxBufs.len() && len > HDR_LEN && len <= BUF_LEN {
            Some(self.rxBufs[id][HDR_LEN..len].to_vec())
        } else {
            None
        };
        if id < self.rxBufs.len() {
            self.rx.pushAvail(id as u16); // recycle the buffer
            self.rx.notify();
        }
        frame
    }
}
