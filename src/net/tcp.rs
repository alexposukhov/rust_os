//! Blocking TCP client: one connection at a time, active open only.
//!
//! Design decisions (kept deliberately small):
//!   * Stop-and-wait sending: one segment (<= 1400 bytes) in flight, resent
//!     up to 5 times at 1 s intervals. Slow but trivially correct.
//!   * Receiving accepts in-order data only; anything else just re-ACKs the
//!     expected sequence number so the peer retransmits. The advertised window
//!     (8 KiB) is smaller than the NIC's receive buffer pool so polling between
//!     sleeps cannot overflow it.
//!   * Incoming checksums are not verified (the virtual network cannot corrupt).

use super::{checksum, Net, NET};
use crate::drivers::console;
use crate::interrupts;
use alloc::vec::Vec;

const FIN: u8 = 0x01;
const SYN: u8 = 0x02;
const RST: u8 = 0x04;
const PSH: u8 = 0x08;
const ACK: u8 = 0x10;
const WINDOW: u16 = 8192;
const SEGMENT: usize = 1400;
const WAIT_TICKS: u64 = 100;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum State {
    SynSent,
    Established,
    Closed,
}

pub(super) struct Conn {
    remoteIp: [u8; 4],
    remotePort: u16,
    localPort: u16,
    /// Next sequence number we will send / oldest unacknowledged one.
    sndNxt: u32,
    sndUna: u32,
    /// Next sequence number we expect from the peer.
    rcvNxt: u32,
    state: State,
    rx: Vec<u8>,
    finRecv: bool,
    reset: bool,
}

fn seqGe(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) >= 0
}

impl Net {
    #[allow(clippy::too_many_arguments)]
    fn tcpSend(&mut self, remoteIp: [u8; 4], remotePort: u16, localPort: u16, seq: u32, ack: u32, flags: u8, payload: &[u8], withMss: bool) -> Result<(), &'static str> {
        let hdrLen = if withMss { 24 } else { 20 };
        let mut s = Vec::with_capacity(hdrLen + payload.len());
        s.extend_from_slice(&localPort.to_be_bytes());
        s.extend_from_slice(&remotePort.to_be_bytes());
        s.extend_from_slice(&seq.to_be_bytes());
        s.extend_from_slice(&ack.to_be_bytes());
        s.push(((hdrLen / 4) as u8) << 4);
        s.push(flags);
        s.extend_from_slice(&WINDOW.to_be_bytes());
        s.extend_from_slice(&[0, 0, 0, 0]); // checksum (filled below), urgent pointer
        if withMss {
            s.extend_from_slice(&[2, 4, 0x05, 0xB4]); // MSS option: 1460
        }
        s.extend_from_slice(payload);
        // The checksum covers a pseudo header (addresses, protocol, length) too.
        let mut ps = Vec::with_capacity(12 + s.len());
        ps.extend_from_slice(&self.ip);
        ps.extend_from_slice(&remoteIp);
        ps.push(0);
        ps.push(6);
        ps.extend_from_slice(&(s.len() as u16).to_be_bytes());
        ps.extend_from_slice(&s);
        let sum = checksum(&ps);
        s[16..18].copy_from_slice(&sum.to_be_bytes());
        self.sendIp(remoteIp, 6, &s, false)
    }

    pub(super) fn handleTcp(&mut self, src: [u8; 4], seg: &[u8]) {
        if seg.len() < 20 {
            return;
        }
        let srcPort = u16::from_be_bytes([seg[0], seg[1]]);
        let dstPort = u16::from_be_bytes([seg[2], seg[3]]);
        let seq = u32::from_be_bytes([seg[4], seg[5], seg[6], seg[7]]);
        let ack = u32::from_be_bytes([seg[8], seg[9], seg[10], seg[11]]);
        let off = (seg[12] >> 4) as usize * 4;
        if off < 20 || off > seg.len() {
            return;
        }
        let flags = seg[13];
        let data = &seg[off..];
        let mut c = match self.tcp.take() {
            Some(c) if c.remoteIp == src && c.remotePort == srcPort && c.localPort == dstPort => c,
            other => {
                self.tcp = other; // not our connection: ignore
                return;
            }
        };
        if flags & RST != 0 {
            c.reset = true;
            c.state = State::Closed;
            self.tcp = Some(c);
            return;
        }
        let mut reply = false;
        match c.state {
            State::SynSent => {
                if flags & (SYN | ACK) == (SYN | ACK) && ack == c.sndNxt {
                    c.rcvNxt = seq.wrapping_add(1);
                    c.sndUna = ack;
                    c.state = State::Established;
                    reply = true;
                }
            }
            State::Established => {
                if flags & ACK != 0 && seqGe(ack, c.sndUna) && seqGe(c.sndNxt, ack) {
                    c.sndUna = ack;
                }
                if seq == c.rcvNxt {
                    if !data.is_empty() {
                        c.rx.extend_from_slice(data);
                        c.rcvNxt = c.rcvNxt.wrapping_add(data.len() as u32);
                        reply = true;
                    }
                    if flags & FIN != 0 {
                        c.rcvNxt = c.rcvNxt.wrapping_add(1);
                        c.finRecv = true;
                        reply = true;
                    }
                } else if !data.is_empty() || flags & (FIN | SYN) != 0 {
                    reply = true; // duplicate or out of order: repeat our ACK
                }
            }
            State::Closed => {}
        }
        let (ip, port, local, nxt, rcv) = (c.remoteIp, c.remotePort, c.localPort, c.sndNxt, c.rcvNxt);
        self.tcp = Some(c);
        if reply {
            let _ = self.tcpSend(ip, port, local, nxt, rcv, ACK, &[], false);
        }
    }
}

fn net() -> Result<&'static mut Net, &'static str> {
    NET.get().as_mut().ok_or("no network interface")
}

/// Sleeps until the next timer tick when the last poll found nothing.
fn idle(handled: usize) {
    if handled == 0 {
        interrupts::waitForInterrupt();
    }
}

pub fn connect(dst: [u8; 4], port: u16) -> Result<(), &'static str> {
    let n = net()?;
    n.tcp = None;
    let hop = if n.onLink(dst) { dst } else { n.gateway };
    n.resolve(hop, true).ok_or("host unreachable (no ARP reply)")?;
    let t = interrupts::ticks();
    let local = 49152 + (t % 16000) as u16;
    let isn = (t as u32).wrapping_mul(2_654_435_761).wrapping_add(0x0123_4567);
    n.tcp = Some(Conn {
        remoteIp: dst,
        remotePort: port,
        localPort: local,
        sndNxt: isn.wrapping_add(1),
        sndUna: isn,
        rcvNxt: 0,
        state: State::SynSent,
        rx: Vec::new(),
        finRecv: false,
        reset: false,
    });
    for _ in 0..4 {
        n.tcpSend(dst, port, local, isn, 0, SYN, &[], true)?;
        let began = interrupts::ticks();
        while interrupts::ticks().wrapping_sub(began) < WAIT_TICKS {
            let handled = n.pollOnce();
            match n.tcp.as_ref().map(|c| c.state) {
                Some(State::Established) => return Ok(()),
                Some(State::SynSent) => {}
                _ => {
                    n.tcp = None;
                    return Err("Connection refused");
                }
            }
            if console::interrupted() {
                n.tcp = None;
                return Err("interrupted");
            }
            idle(handled);
        }
    }
    n.tcp = None;
    Err("Connection timed out")
}

/// Sends all of `data`, waiting for each segment to be acknowledged.
pub fn send(data: &[u8]) -> Result<(), &'static str> {
    let n = net()?;
    for chunk in data.chunks(SEGMENT) {
        let (ip, port, local, seq) = match n.tcp.as_ref() {
            Some(c) if c.state == State::Established => (c.remoteIp, c.remotePort, c.localPort, c.sndNxt),
            _ => return Err("Connection closed"),
        };
        let end = seq.wrapping_add(chunk.len() as u32);
        if let Some(c) = n.tcp.as_mut() {
            c.sndNxt = end;
        }
        let mut acked = false;
        for _ in 0..5 {
            let rcv = n.tcp.as_ref().map(|c| c.rcvNxt).unwrap_or(0);
            n.tcpSend(ip, port, local, seq, rcv, PSH | ACK, chunk, false)?;
            let began = interrupts::ticks();
            while interrupts::ticks().wrapping_sub(began) < WAIT_TICKS {
                let handled = n.pollOnce();
                match n.tcp.as_ref() {
                    Some(c) if c.reset => return Err("Connection reset by peer"),
                    Some(c) if seqGe(c.sndUna, end) => {
                        acked = true;
                        break;
                    }
                    Some(_) => {}
                    None => return Err("Connection closed"),
                }
                if console::interrupted() {
                    return Err("interrupted");
                }
                idle(handled);
            }
            if acked {
                break;
            }
        }
        if !acked {
            return Err("send timed out");
        }
    }
    Ok(())
}

/// Collects incoming data until the peer closes, `complete(data so far)` says
/// the message is finished, `maxBytes` is reached, or nothing arrives for `idleTicks`.
pub fn receive(maxBytes: usize, idleTicks: u64, complete: &dyn Fn(&[u8]) -> bool) -> Result<Vec<u8>, &'static str> {
    let n = net()?;
    let mut out: Vec<u8> = Vec::new();
    let mut lastData = interrupts::ticks();
    loop {
        let handled = n.pollOnce();
        let mut fresh = false;
        let mut finished = false;
        match n.tcp.as_mut() {
            Some(c) => {
                if !c.rx.is_empty() {
                    out.extend_from_slice(&c.rx);
                    c.rx.clear();
                    lastData = interrupts::ticks();
                    fresh = true;
                }
                finished = c.finRecv || c.reset;
            }
            None => finished = true,
        }
        if finished || out.len() >= maxBytes || (fresh && complete(&out)) {
            return Ok(out);
        }
        if console::interrupted() {
            return Err("interrupted");
        }
        if interrupts::ticks().wrapping_sub(lastData) > idleTicks {
            return if out.is_empty() { Err("Connection timed out") } else { Ok(out) };
        }
        idle(handled);
    }
}

/// Sends FIN, gives the peer a moment to answer, and forgets the connection.
pub fn close() {
    let n = match NET.get().as_mut() {
        Some(n) => n,
        None => return,
    };
    let info = n.tcp.as_ref().filter(|c| c.state == State::Established).map(|c| (c.remoteIp, c.remotePort, c.localPort, c.sndNxt, c.rcvNxt));
    if let Some((ip, port, local, seq, ack)) = info {
        let _ = n.tcpSend(ip, port, local, seq, ack, FIN | ACK, &[], false);
        let began = interrupts::ticks();
        while interrupts::ticks().wrapping_sub(began) < 20 {
            let handled = n.pollOnce();
            idle(handled);
        }
    }
    n.tcp = None;
}
