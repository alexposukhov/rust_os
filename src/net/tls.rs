//! TLS 1.2 client (RFC 5246) with exactly one key exchange and cipher family:
//! ECDHE over X25519 (RFC 8422) + AES-128-GCM (RFC 5288), SHA-256 PRF, for
//! TLS_ECDHE_{RSA,ECDSA}_WITH_AES_128_GCM_SHA256. Almost every public HTTPS
//! server still accepts that suite.
//!
//! SECURITY LIMITATION (deliberate scope decision): the server certificate and
//! its ServerKeyExchange signature are NOT verified. Traffic is encrypted and
//! integrity-protected against passive observers, but an active
//! man-in-the-middle can impersonate a server. Verifying needs an X.509
//! parser, RSA/ECDSA signature checks and a root-CA store, which is a
//! separate piece of work. Do not enter real passwords with this client.
//!
//! Other design decisions: records are read through a byte buffer fed by the
//! blocking TCP layer; the whole handshake transcript is kept in memory and
//! hashed once per Finished message; no session resumption, no renegotiation,
//! no client certificates.

use super::crypto::{aes::Gcm, random, sha256, x25519};
use super::tcp;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

const HANDSHAKE_IDLE_TICKS: u64 = 1000;
const CT_CCS: u8 = 20;
const CT_ALERT: u8 = 21;
const CT_HANDSHAKE: u8 = 22;
const CT_DATA: u8 = 23;
const HS_CLIENT_HELLO: u8 = 1;
const HS_SERVER_HELLO: u8 = 2;
const HS_CERTIFICATE: u8 = 11;
const HS_SERVER_KEY_EXCHANGE: u8 = 12;
const HS_SERVER_HELLO_DONE: u8 = 14;
const HS_CLIENT_KEY_EXCHANGE: u8 = 16;
const HS_FINISHED: u8 = 20;
const SUITE_RSA: u16 = 0xC02F;
const SUITE_ECDSA: u16 = 0xC02B;
const MAX_FRAGMENT: usize = 16384;
/// Upper bound for one record from the peer (16 KiB + cipher expansion).
const MAX_RECORD: usize = MAX_FRAGMENT + 2048;

type TlsResult<T> = Result<T, String>;

struct Direction {
    gcm: Gcm,
    /// 4-byte implicit part of the GCM nonce from the key block.
    salt: [u8; 4],
    seq: u64,
}

pub struct Session {
    /// Raw bytes from TCP not yet consumed as records.
    raw: Vec<u8>,
    /// Handshake bytes not yet consumed as messages (messages may span records).
    hsBuf: Vec<u8>,
    transcript: Vec<u8>,
    send: Option<Direction>,
    recv: Option<Direction>,
}

fn alertName(code: u8) -> &'static str {
    match code {
        0 => "close_notify",
        10 => "unexpected_message",
        20 => "bad_record_mac",
        40 => "handshake_failure",
        42 => "bad_certificate",
        47 => "illegal_parameter",
        70 => "protocol_version",
        71 => "insufficient_security",
        80 => "internal_error",
        112 => "unrecognized_name",
        _ => "unknown",
    }
}

/// TLS 1.2 PRF (P_SHA256, RFC 5246 section 5).
fn prf(secret: &[u8], label: &str, seed: &[u8], len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + 32);
    let mut a = sha256::hmac(secret, &[label.as_bytes(), seed]);
    while out.len() < len {
        out.extend_from_slice(&sha256::hmac(secret, &[&a, label.as_bytes(), seed]));
        a = sha256::hmac(secret, &[&a]);
    }
    out.truncate(len);
    out
}

fn put16(v: &mut Vec<u8>, x: usize) {
    v.extend_from_slice(&(x as u16).to_be_bytes());
}

fn hsMessage(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(body.len() + 4);
    m.push(kind);
    m.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
    m.extend_from_slice(body);
    m
}

fn nonce(salt: &[u8; 4], explicit: &[u8]) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[..4].copy_from_slice(salt);
    n[4..].copy_from_slice(explicit);
    n
}

fn aad(seq: u64, kind: u8, len: usize) -> [u8; 13] {
    let mut a = [0u8; 13];
    a[..8].copy_from_slice(&seq.to_be_bytes());
    a[8] = kind;
    a[9] = 3;
    a[10] = 3;
    a[11..].copy_from_slice(&(len as u16).to_be_bytes());
    a
}

fn clientHello(random: &[u8; 32], host: &str) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&[3, 3]);
    b.extend_from_slice(random);
    b.push(0); // empty session id: no resumption
    put16(&mut b, 4);
    b.extend_from_slice(&SUITE_RSA.to_be_bytes());
    b.extend_from_slice(&SUITE_ECDSA.to_be_bytes());
    b.extend_from_slice(&[1, 0]); // compression: null only
    let mut ext = Vec::new();
    if super::parseIp(host).is_none() {
        // server_name (SNI); omitted for IP literals, which are not allowed in it.
        ext.extend_from_slice(&[0, 0]);
        put16(&mut ext, host.len() + 5);
        put16(&mut ext, host.len() + 3);
        ext.push(0);
        put16(&mut ext, host.len());
        ext.extend_from_slice(host.as_bytes());
    }
    ext.extend_from_slice(&[0, 10, 0, 4, 0, 2, 0, 0x1d]); // supported_groups: x25519
    ext.extend_from_slice(&[0, 11, 0, 2, 1, 0]); // ec_point_formats: uncompressed
    // signature_algorithms: the server needs a non-empty list; we do not verify the answer.
    ext.extend_from_slice(&[0, 13, 0, 12, 0, 10, 4, 1, 8, 4, 4, 3, 5, 1, 6, 1]);
    put16(&mut b, ext.len());
    b.extend_from_slice(&ext);
    hsMessage(HS_CLIENT_HELLO, &b)
}

impl Session {
    /// Performs the handshake over the already-open TCP connection.
    pub fn connect(host: &str) -> TlsResult<Session> {
        let mut s = Session { raw: Vec::new(), hsBuf: Vec::new(), transcript: Vec::new(), send: None, recv: None };
        let mut clientRandom = [0u8; 32];
        random::fill(&mut clientRandom);
        let hello = clientHello(&clientRandom, host);
        s.transcript.extend_from_slice(&hello);
        s.writeRecord(CT_HANDSHAKE, 0x0301, &hello)?;

        // ServerHello .. ServerHelloDone
        let mut serverRandom = [0u8; 32];
        let mut serverPub: Option<[u8; 32]> = None;
        let mut gotHello = false;
        loop {
            let (kind, body) = s.nextHandshake()?;
            match kind {
                HS_SERVER_HELLO => {
                    if body.len() < 38 || body[0] != 3 || body[1] != 3 {
                        return Err(String::from("TLS: server does not speak TLS 1.2"));
                    }
                    serverRandom.copy_from_slice(&body[2..34]);
                    let sid = body[34] as usize;
                    let at = 35 + sid;
                    if body.len() < at + 3 {
                        return Err(String::from("TLS: malformed ServerHello"));
                    }
                    let suite = u16::from_be_bytes([body[at], body[at + 1]]);
                    if suite != SUITE_RSA && suite != SUITE_ECDSA {
                        return Err(format!("TLS: server chose unsupported cipher suite {:04x}", suite));
                    }
                    gotHello = true;
                }
                HS_CERTIFICATE => {} // not verified, see the module note
                HS_SERVER_KEY_EXCHANGE => {
                    // curve_type(1)=named_curve, curve(2)=x25519, len(1)=32, point; signature ignored
                    if body.len() < 37 || body[0] != 3 || body[1] != 0 || body[2] != 0x1d || body[3] != 32 {
                        return Err(String::from("TLS: server key exchange is not X25519"));
                    }
                    let mut p = [0u8; 32];
                    p.copy_from_slice(&body[4..36]);
                    serverPub = Some(p);
                }
                HS_SERVER_HELLO_DONE => break,
                _ => {} // CertificateRequest, CertificateStatus ...: ignored
            }
        }
        let serverPub = match (gotHello, serverPub) {
            (true, Some(p)) => p,
            _ => return Err(String::from("TLS: incomplete server handshake")),
        };

        // Key exchange
        let mut priv32 = [0u8; 32];
        random::fill(&mut priv32);
        let pubKey = x25519::x25519(&priv32, &x25519::BASE_POINT);
        let premaster = x25519::x25519(&priv32, &serverPub);
        if premaster == [0u8; 32] {
            return Err(String::from("TLS: invalid server public key"));
        }
        let mut body = Vec::with_capacity(33);
        body.push(32);
        body.extend_from_slice(&pubKey);
        let cke = hsMessage(HS_CLIENT_KEY_EXCHANGE, &body);
        s.transcript.extend_from_slice(&cke);
        s.writeRecord(CT_HANDSHAKE, 0x0303, &cke)?;

        let mut seed = Vec::with_capacity(64);
        seed.extend_from_slice(&clientRandom);
        seed.extend_from_slice(&serverRandom);
        let master = prf(&premaster, "master secret", &seed, 48);
        seed.clear();
        seed.extend_from_slice(&serverRandom);
        seed.extend_from_slice(&clientRandom);
        let block = prf(&master, "key expansion", &seed, 40);
        let mk = |k: &[u8], salt: &[u8]| {
            let mut key = [0u8; 16];
            key.copy_from_slice(k);
            let mut sl = [0u8; 4];
            sl.copy_from_slice(salt);
            Direction { gcm: Gcm::new(&key), salt: sl, seq: 0 }
        };
        let clientDir = mk(&block[0..16], &block[32..36]);
        let serverDir = mk(&block[16..32], &block[36..40]);

        // ChangeCipherSpec + Finished (first encrypted record)
        s.writeRecord(CT_CCS, 0x0303, &[1])?;
        s.send = Some(clientDir);
        let verify = prf(&master, "client finished", &sha256::sha256(&s.transcript), 12);
        let fin = hsMessage(HS_FINISHED, &verify);
        s.transcript.extend_from_slice(&fin);
        s.writeRecord(CT_HANDSHAKE, 0x0303, &fin)?;

        // Server's ChangeCipherSpec + Finished
        let expected = prf(&master, "server finished", &sha256::sha256(&s.transcript), 12);
        loop {
            let (kind, data) = s.readRecord(HANDSHAKE_IDLE_TICKS)?;
            match kind {
                CT_CCS => break,
                CT_ALERT => {
                    let code = data.get(1).copied().unwrap_or(0);
                    return Err(format!("TLS: server alert {} ({})", code, alertName(code)));
                }
                _ => return Err(String::from("TLS: unexpected record before ChangeCipherSpec")),
            }
        }
        s.recv = Some(serverDir);
        let (kind, got) = s.nextHandshake()?;
        let mut diff = (kind != HS_FINISHED) as u8 | (got.len() != 12) as u8;
        for (a, b) in expected.iter().zip(got.iter()) {
            diff |= a ^ b;
        }
        if diff != 0 {
            return Err(String::from("TLS: server Finished does not verify"));
        }
        Ok(s)
    }

    /// Reads from TCP until `raw` holds at least `n` bytes.
    fn fill(&mut self, n: usize, idleTicks: u64) -> TlsResult<()> {
        while self.raw.len() < n {
            let missing = n - self.raw.len();
            let more = tcp::receive(missing, idleTicks, &|d| d.len() >= missing).map_err(String::from)?;
            if more.is_empty() {
                return Err(String::from("Connection closed during TLS"));
            }
            self.raw.extend_from_slice(&more);
        }
        Ok(())
    }

    /// Reads one record, decrypting it when the server's keys are active.
    fn readRecord(&mut self, idleTicks: u64) -> TlsResult<(u8, Vec<u8>)> {
        self.fill(5, idleTicks)?;
        let kind = self.raw[0];
        let len = u16::from_be_bytes([self.raw[3], self.raw[4]]) as usize;
        if len > MAX_RECORD {
            return Err(String::from("TLS: oversized record"));
        }
        self.fill(5 + len, idleTicks)?;
        let frag: Vec<u8> = self.raw[5..5 + len].to_vec();
        self.raw.drain(..5 + len);
        match self.recv.as_mut() {
            Some(d) if kind != CT_CCS => {
                if frag.len() < 24 {
                    return Err(String::from("TLS: short encrypted record"));
                }
                let plainLen = frag.len() - 24;
                let n = nonce(&d.salt, &frag[..8]);
                let plain = d.gcm.open(&n, &aad(d.seq, kind, plainLen), &frag[8..]).ok_or_else(|| String::from("TLS: bad record MAC (corrupt or forged data)"))?;
                d.seq += 1;
                Ok((kind, plain))
            }
            _ => Ok((kind, frag)),
        }
    }

    /// Next whole handshake message (type, body); also appended to the transcript.
    fn nextHandshake(&mut self) -> TlsResult<(u8, Vec<u8>)> {
        loop {
            if self.hsBuf.len() >= 4 {
                let len = u32::from_be_bytes([0, self.hsBuf[1], self.hsBuf[2], self.hsBuf[3]]) as usize;
                if self.hsBuf.len() >= 4 + len {
                    let msg: Vec<u8> = self.hsBuf.drain(..4 + len).collect();
                    // The server's Finished hash was computed before this message arrived,
                    // so recording it here afterwards is harmless.
                    self.transcript.extend_from_slice(&msg);
                    return Ok((msg[0], msg[4..].to_vec()));
                }
            }
            let (kind, data) = self.readRecord(HANDSHAKE_IDLE_TICKS)?;
            match kind {
                CT_HANDSHAKE => self.hsBuf.extend_from_slice(&data),
                CT_ALERT => {
                    let code = data.get(1).copied().unwrap_or(0);
                    return Err(format!("TLS: server alert {} ({})", code, alertName(code)));
                }
                _ => return Err(String::from("TLS: unexpected record during handshake")),
            }
        }
    }

    fn writeRecord(&mut self, kind: u8, version: u16, data: &[u8]) -> TlsResult<()> {
        let mut rec = Vec::with_capacity(data.len() + 29);
        rec.push(kind);
        rec.extend_from_slice(&version.to_be_bytes());
        match self.send.as_mut() {
            Some(d) if kind != CT_CCS => {
                let explicit = d.seq.to_be_bytes();
                let sealed = d.gcm.seal(&nonce(&d.salt, &explicit), &aad(d.seq, kind, data.len()), data);
                d.seq += 1;
                put16(&mut rec, 8 + sealed.len());
                rec.extend_from_slice(&explicit);
                rec.extend_from_slice(&sealed);
            }
            _ => {
                put16(&mut rec, data.len());
                rec.extend_from_slice(data);
            }
        }
        tcp::send(&rec).map_err(String::from)
    }

    pub fn send(&mut self, data: &[u8]) -> TlsResult<()> {
        for chunk in data.chunks(MAX_FRAGMENT) {
            self.writeRecord(CT_DATA, 0x0303, chunk)?;
        }
        Ok(())
    }

    /// Same contract as `tcp::receive`, but for decrypted application data.
    pub fn receive(&mut self, maxBytes: usize, idleTicks: u64, complete: &dyn Fn(&[u8]) -> bool) -> TlsResult<Vec<u8>> {
        let mut out: Vec<u8> = Vec::new();
        loop {
            match self.readRecord(idleTicks) {
                Ok((CT_DATA, data)) => {
                    out.extend_from_slice(&data);
                    if out.len() >= maxBytes || complete(&out) {
                        return Ok(out);
                    }
                }
                Ok((CT_ALERT, data)) => {
                    let code = data.get(1).copied().unwrap_or(0);
                    if code == 0 || !out.is_empty() {
                        return Ok(out); // close_notify: normal end of the response
                    }
                    return Err(format!("TLS: server alert {} ({})", code, alertName(code)));
                }
                Ok(_) => {} // stray handshake records (e.g. NewSessionTicket) are ignored
                // Connection ended or went quiet: hand back what we have.
                Err(e) => return if out.is_empty() { Err(e) } else { Ok(out) },
            }
        }
    }

    /// Sends close_notify; the caller then closes TCP.
    pub fn close(&mut self) {
        let _ = self.writeRecord(CT_ALERT, 0x0303, &[1, 0]);
    }
}
