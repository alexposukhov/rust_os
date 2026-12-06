//! DNS resolver: one A-record query over UDP to the configured server.

use super::{parseIp, NET, DNS_LOCAL_PORT};
use crate::drivers::console;
use crate::interrupts;
use alloc::vec::Vec;

const TRIES: usize = 3;
const WAIT_TICKS: u64 = 100;

/// Resolves a dotted address or a host name to an IPv4 address.
pub fn resolve(name: &str) -> Result<[u8; 4], &'static str> {
    if let Some(ip) = parseIp(name) {
        return Ok(ip);
    }
    let n = NET.get().as_mut().ok_or("no network interface")?;
    let id = (interrupts::ticks() as u16) ^ 0xBEEF;
    let mut q: Vec<u8> = Vec::new();
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]); // recursion desired, 1 question
    for label in name.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err("invalid host name");
        }
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 1, 0, 1]); // root label, type A, class IN
    let dns = n.dns;
    for _ in 0..TRIES {
        n.udpIn = None;
        n.sendUdp(dns, 53, DNS_LOCAL_PORT, &q)?;
        let began = interrupts::ticks();
        while interrupts::ticks().wrapping_sub(began) < WAIT_TICKS {
            let handled = n.pollOnce();
            if let Some(r) = n.udpIn.take() {
                if r.len() >= 2 && u16::from_be_bytes([r[0], r[1]]) == id {
                    return parseAnswer(&r);
                }
            }
            if console::interrupted() {
                return Err("interrupted");
            }
            if handled == 0 {
                interrupts::waitForInterrupt();
            }
        }
    }
    Err("DNS server did not answer")
}

/// Skips a (possibly compressed) name; returns the position after it.
fn skipName(r: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        let len = *r.get(pos)?;
        if len == 0 {
            return Some(pos + 1);
        }
        if len & 0xC0 == 0xC0 {
            return Some(pos + 2);
        }
        pos += 1 + len as usize;
    }
}

fn parseAnswer(r: &[u8]) -> Result<[u8; 4], &'static str> {
    if r.len() < 12 || r[2] & 0x80 == 0 {
        return Err("bad DNS reply");
    }
    match r[3] & 15 {
        0 => {}
        3 => return Err("host not found"),
        _ => return Err("DNS server error"),
    }
    let questions = u16::from_be_bytes([r[4], r[5]]);
    let answers = u16::from_be_bytes([r[6], r[7]]);
    let mut pos = 12;
    for _ in 0..questions {
        pos = skipName(r, pos).ok_or("bad DNS reply")? + 4;
    }
    for _ in 0..answers {
        pos = skipName(r, pos).ok_or("bad DNS reply")?;
        if pos + 10 > r.len() {
            return Err("bad DNS reply");
        }
        let kind = u16::from_be_bytes([r[pos], r[pos + 1]]);
        let rdLen = u16::from_be_bytes([r[pos + 8], r[pos + 9]]) as usize;
        pos += 10;
        if pos + rdLen > r.len() {
            return Err("bad DNS reply");
        }
        if kind == 1 && rdLen == 4 {
            return Ok([r[pos], r[pos + 1], r[pos + 2], r[pos + 3]]);
        }
        pos += rdLen; // e.g. CNAME: keep looking for the A record
    }
    Err("no address for this host")
}
