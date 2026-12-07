//! Minimal network stack on top of the virtio-net driver: Ethernet, ARP,
//! IPv4, ICMP echo (ping), UDP (for DNS), a blocking TCP client (tcp.rs),
//! a DNS resolver (dns.rs), an HTTP/1.0 client (http.rs) and TLS 1.2 for https://
//! (tls.rs, crypto/). No TCP server.
//!
//! Design decisions:
//!   * No interrupts: frames are received by polling (`pollOnce`), which the
//!     only user today (`ping`) does while it waits. ARP requests and ICMP
//!     echo requests addressed to us are answered during that polling.
//!   * Static addressing with QEMU user-mode (SLIRP) defaults: 10.0.2.15/24,
//!     gateway 10.0.2.2. `ifconfig` can change it.

pub mod http;
mod dns;
mod tcp;
mod crypto;
mod tls;

use crate::drivers::virtionet::NetDevice;
use crate::interrupts;
use crate::sync::Global;
use alloc::string::String;
use alloc::vec::Vec;

const ETH_ARP: u16 = 0x0806;
const ETH_IPV4: u16 = 0x0800;
const BROADCAST_MAC: [u8; 6] = [0xFF; 6];
const ECHO_ID: u16 = 0x5253;
const ARP_CACHE_MAX: usize = 16;
const ARP_WAIT_TICKS: u64 = 100;
const ARP_TRIES: usize = 3;
/// Local UDP port our DNS queries come from (replies to it are kept for the resolver).
const DNS_LOCAL_PORT: u16 = 40053;

struct EchoReply {
    from: [u8; 4],
    id: u16,
    seq: u16,
    ttl: u8,
}

struct Net {
    dev: NetDevice,
    mac: [u8; 6],
    ip: [u8; 4],
    mask: [u8; 4],
    gateway: [u8; 4],
    /// DNS server (QEMU's built-in one by default).
    dns: [u8; 4],
    tcp: Option<tcp::Conn>,
    /// Last UDP payload received on DNS_LOCAL_PORT.
    udpIn: Option<Vec<u8>>,
    arp: Vec<([u8; 4], [u8; 6])>,
    reply: Option<EchoReply>,
    ipId: u16,
}

static NET: Global<Option<Net>> = Global::new(None);

/// Copy of the interface settings for display.
pub struct Info {
    pub mac: [u8; 6],
    pub ip: [u8; 4],
    pub mask: [u8; 4],
    pub gateway: [u8; 4],
}

/// Probes for a virtio-net device at boot; silent success path, one line otherwise.
pub fn init() {
    match NetDevice::open() {
        Ok(dev) => {
            let mac = dev.mac();
            *NET.get() = Some(Net {
                dev,
                mac,
                ip: [10, 0, 2, 15],
                mask: [255, 255, 255, 0],
                gateway: [10, 0, 2, 2],
                dns: [10, 0, 2, 3],
                tcp: None,
                udpIn: None,
                arp: Vec::new(),
                reply: None,
                ipId: 1,
            });
            println!("net: eth0 {} {}", macString(&mac), ipString(&[10, 0, 2, 15]));
        }
        Err(e) => println!("net: no interface ({})", e),
    }
}

pub fn info() -> Option<Info> {
    NET.get().as_ref().map(|n| Info { mac: n.mac, ip: n.ip, mask: n.mask, gateway: n.gateway })
}

pub fn configure(ip: [u8; 4], mask: [u8; 4], gateway: [u8; 4]) -> Result<(), &'static str> {
    let n = NET.get().as_mut().ok_or("no network interface")?;
    n.ip = ip;
    n.mask = mask;
    n.gateway = gateway;
    n.arp.clear();
    Ok(())
}

pub fn parseIp(s: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut count = 0;
    for part in s.split('.') {
        if count == 4 || part.is_empty() || part.len() > 3 {
            return None;
        }
        out[count] = part.parse::<u8>().ok()?;
        count += 1;
    }
    if count == 4 {
        Some(out)
    } else {
        None
    }
}

pub fn ipString(ip: &[u8; 4]) -> String {
    alloc::format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

pub fn macString(m: &[u8; 6]) -> String {
    alloc::format!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", m[0], m[1], m[2], m[3], m[4], m[5])
}

/// One's-complement Internet checksum (IPv4 header, ICMP).
fn checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut i = 0;
    while i + 1 < data.len() {
        sum += u16::from_be_bytes([data[i], data[i + 1]]) as u32;
        i += 2;
    }
    if i < data.len() {
        sum += (data[i] as u32) << 8;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

fn ethFrame(dst: [u8; 6], src: [u8; 6], etherType: u16, payload: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(60.max(14 + payload.len()));
    f.extend_from_slice(&dst);
    f.extend_from_slice(&src);
    f.extend_from_slice(&etherType.to_be_bytes());
    f.extend_from_slice(payload);
    while f.len() < 60 {
        f.push(0); // minimum Ethernet frame size
    }
    f
}

fn arpPacket(op: u16, senderMac: [u8; 6], senderIp: [u8; 4], targetMac: [u8; 6], targetIp: [u8; 4]) -> Vec<u8> {
    let mut p = Vec::with_capacity(28);
    p.extend_from_slice(&[0, 1, 8, 0, 6, 4]); // Ethernet, IPv4, address sizes
    p.extend_from_slice(&op.to_be_bytes());
    p.extend_from_slice(&senderMac);
    p.extend_from_slice(&senderIp);
    p.extend_from_slice(&targetMac);
    p.extend_from_slice(&targetIp);
    p
}

impl Net {
    fn learn(&mut self, ip: [u8; 4], mac: [u8; 6]) {
        if let Some(e) = self.arp.iter_mut().find(|e| e.0 == ip) {
            e.1 = mac;
            return;
        }
        if self.arp.len() == ARP_CACHE_MAX {
            self.arp.remove(0);
        }
        self.arp.push((ip, mac));
    }

    fn lookup(&self, ip: [u8; 4]) -> Option<[u8; 6]> {
        self.arp.iter().find(|e| e.0 == ip).map(|e| e.1)
    }

    fn onLink(&self, ip: [u8; 4]) -> bool {
        (0..4).all(|i| ip[i] & self.mask[i] == self.ip[i] & self.mask[i])
    }

    /// Processes every frame waiting in the receive queue.
    /// Returns how many frames were handled (callers sleep only when it is 0).
    fn pollOnce(&mut self) -> usize {
        let mut handled = 0;
        while let Some(frame) = self.dev.receive() {
            self.handleFrame(&frame);
            handled += 1;
        }
        handled
    }

    fn handleFrame(&mut self, f: &[u8]) {
        if f.len() < 14 {
            return;
        }
        match u16::from_be_bytes([f[12], f[13]]) {
            ETH_ARP => self.handleArp(&f[14..]),
            ETH_IPV4 => {
                let mut src = [0u8; 6];
                src.copy_from_slice(&f[6..12]);
                self.handleIp(&f[14..], src);
            }
            _ => {}
        }
    }

    fn handleArp(&mut self, p: &[u8]) {
        if p.len() < 28 {
            return;
        }
        let op = u16::from_be_bytes([p[6], p[7]]);
        let mut senderMac = [0u8; 6];
        let mut senderIp = [0u8; 4];
        let mut targetIp = [0u8; 4];
        senderMac.copy_from_slice(&p[8..14]);
        senderIp.copy_from_slice(&p[14..18]);
        targetIp.copy_from_slice(&p[24..28]);
        self.learn(senderIp, senderMac);
        if op == 1 && targetIp == self.ip {
            let reply = arpPacket(2, self.mac, self.ip, senderMac, senderIp);
            let _ = self.dev.send(&ethFrame(senderMac, self.mac, ETH_ARP, &reply));
        }
    }

    fn handleIp(&mut self, p: &[u8], srcMac: [u8; 6]) {
        if p.len() < 20 || p[0] >> 4 != 4 {
            return;
        }
        let ihl = (p[0] & 15) as usize * 4;
        let total = u16::from_be_bytes([p[2], p[3]]) as usize;
        if ihl < 20 || total < ihl || total > p.len() {
            return;
        }
        let mut src = [0u8; 4];
        let mut dst = [0u8; 4];
        src.copy_from_slice(&p[12..16]);
        dst.copy_from_slice(&p[16..20]);
        if dst != self.ip && dst != [255, 255, 255, 255] {
            return;
        }
        self.learn(src, srcMac);
        let payload = &p[ihl..total];
        match p[9] {
            6 => {
                self.handleTcp(src, payload);
                return;
            }
            17 => {
                self.handleUdp(payload);
                return;
            }
            1 => {}
            _ => return,
        }
        if payload.len() < 8 {
            return;
        }
        match payload[0] {
            8 => {
                // Echo request: answer with the same identifier/sequence/data.
                let mut icmp = payload.to_vec();
                icmp[0] = 0;
                icmp[2] = 0;
                icmp[3] = 0;
                let sum = checksum(&icmp);
                icmp[2..4].copy_from_slice(&sum.to_be_bytes());
                let _ = self.sendIp(src, 1, &icmp, false);
            }
            0 => {
                self.reply = Some(EchoReply {
                    from: src,
                    id: u16::from_be_bytes([payload[4], payload[5]]),
                    seq: u16::from_be_bytes([payload[6], payload[7]]),
                    ttl: p[8],
                });
            }
            _ => {}
        }
    }

    /// Keeps the payload of UDP datagrams addressed to our DNS client port.
    fn handleUdp(&mut self, d: &[u8]) {
        if d.len() < 8 {
            return;
        }
        let dstPort = u16::from_be_bytes([d[2], d[3]]);
        let len = (u16::from_be_bytes([d[4], d[5]]) as usize).clamp(8, d.len());
        if dstPort == DNS_LOCAL_PORT {
            self.udpIn = Some(d[8..len].to_vec());
        }
    }

    fn sendUdp(&mut self, dst: [u8; 4], dstPort: u16, srcPort: u16, payload: &[u8]) -> Result<(), &'static str> {
        let mut u = Vec::with_capacity(8 + payload.len());
        u.extend_from_slice(&srcPort.to_be_bytes());
        u.extend_from_slice(&dstPort.to_be_bytes());
        u.extend_from_slice(&((8 + payload.len()) as u16).to_be_bytes());
        u.extend_from_slice(&[0, 0]); // checksum 0 = none (allowed for IPv4)
        u.extend_from_slice(payload);
        self.sendIp(dst, 17, &u, true)
    }

    /// MAC for `ip`; with `wait`, sends ARP requests and polls for the answer.
    fn resolve(&mut self, ip: [u8; 4], wait: bool) -> Option<[u8; 6]> {
        if let Some(m) = self.lookup(ip) {
            return Some(m);
        }
        if !wait {
            return None;
        }
        for _ in 0..ARP_TRIES {
            let req = arpPacket(1, self.mac, self.ip, [0; 6], ip);
            if self.dev.send(&ethFrame(BROADCAST_MAC, self.mac, ETH_ARP, &req)).is_err() {
                return None;
            }
            let began = interrupts::ticks();
            while interrupts::ticks().wrapping_sub(began) < ARP_WAIT_TICKS {
                self.pollOnce();
                if let Some(m) = self.lookup(ip) {
                    return Some(m);
                }
                interrupts::waitForInterrupt();
            }
        }
        None
    }

    fn sendIp(&mut self, dst: [u8; 4], proto: u8, payload: &[u8], wait: bool) -> Result<(), &'static str> {
        let nextHop = if self.onLink(dst) { dst } else { self.gateway };
        let mac = self.resolve(nextHop, wait).ok_or("host unreachable (no ARP reply)")?;
        let total = 20 + payload.len();
        let mut h = Vec::with_capacity(total);
        h.push(0x45); // IPv4, 20-byte header
        h.push(0);
        h.extend_from_slice(&(total as u16).to_be_bytes());
        self.ipId = self.ipId.wrapping_add(1);
        h.extend_from_slice(&self.ipId.to_be_bytes());
        h.extend_from_slice(&[0x40, 0]); // don't fragment
        h.push(64); // TTL
        h.push(proto);
        h.extend_from_slice(&[0, 0]);
        h.extend_from_slice(&self.ip);
        h.extend_from_slice(&dst);
        let sum = checksum(&h);
        h[10..12].copy_from_slice(&sum.to_be_bytes());
        h.extend_from_slice(payload);
        self.dev.send(&ethFrame(mac, self.mac, ETH_IPV4, &h))
    }
}

/// Sends one ICMP echo request to `dst` and waits up to one second.
/// Ok(Some((ttl, milliseconds))) on reply, Ok(None) on timeout.
pub fn ping(dst: [u8; 4], seq: u16) -> Result<Option<(u8, u64)>, &'static str> {
    let n = NET.get().as_mut().ok_or("no network interface")?;
    n.reply = None;
    let mut icmp: Vec<u8> = Vec::with_capacity(40);
    icmp.extend_from_slice(&[8, 0, 0, 0]);
    icmp.extend_from_slice(&ECHO_ID.to_be_bytes());
    icmp.extend_from_slice(&seq.to_be_bytes());
    for i in 0..32u8 {
        icmp.push(b'a' + i % 26);
    }
    let sum = checksum(&icmp);
    icmp[2..4].copy_from_slice(&sum.to_be_bytes());
    n.sendIp(dst, 1, &icmp, true)?;
    let began = interrupts::ticks();
    loop {
        n.pollOnce();
        if let Some(r) = n.reply.take() {
            if r.id == ECHO_ID && r.seq == seq && r.from == dst {
                let ticks = interrupts::ticks().wrapping_sub(began);
                return Ok(Some((r.ttl, ticks * 1000 / interrupts::TICK_HZ)));
            }
        }
        if interrupts::ticks().wrapping_sub(began) >= interrupts::TICK_HZ {
            return Ok(None);
        }
        interrupts::waitForInterrupt();
    }
}
