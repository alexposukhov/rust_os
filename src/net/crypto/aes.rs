//! AES-128 (FIPS 197) and AES-GCM (NIST SP 800-38D).
//!
//! Known limitation: the S-box lookup is indexed by secret bytes, so it is not
//! constant-time against cache-timing attacks. There is no co-resident
//! attacker on this single-user, single-core kernel, so we accept that for
//! simplicity (a bit-sliced AES would be the fix). The GHASH multiplication is
//! branch-free per bit.

use alloc::vec::Vec;

/// S-box computed at compile time (multiplicative inverse in GF(2^8) followed
/// by the FIPS 197 affine transform) instead of typing 256 constants.
const SBOX: [u8; 256] = {
    let mut s = [0u8; 256];
    let mut p: u8 = 1;
    let mut q: u8 = 1;
    loop {
        // p *= 3 in GF(2^8)
        p = p ^ (p << 1) ^ (if p & 0x80 != 0 { 0x1b } else { 0 });
        // q /= 3 (multiplicative inverse step)
        q ^= q << 1;
        q ^= q << 2;
        q ^= q << 4;
        if q & 0x80 != 0 {
            q ^= 0x09;
        }
        let x = q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4);
        s[p as usize] = x ^ 0x63;
        if p == 1 {
            break;
        }
    }
    s[0] = 0x63;
    s
};

fn xtime(x: u8) -> u8 {
    (x << 1) ^ (if x & 0x80 != 0 { 0x1b } else { 0 })
}

#[derive(Clone)]
pub struct Aes128 {
    roundKeys: [[u8; 16]; 11],
}

impl Aes128 {
    pub fn new(key: &[u8; 16]) -> Self {
        let mut rk = [[0u8; 16]; 11];
        rk[0] = *key;
        let mut rcon = 1u8;
        for r in 1..11 {
            let prev = rk[r - 1];
            let mut t = [SBOX[prev[13] as usize] ^ rcon, SBOX[prev[14] as usize], SBOX[prev[15] as usize], SBOX[prev[12] as usize]];
            rcon = xtime(rcon);
            for i in 0..4 {
                for j in 0..4 {
                    t[j] ^= prev[4 * i + j];
                    rk[r][4 * i + j] = t[j];
                }
            }
        }
        Aes128 { roundKeys: rk }
    }

    pub fn encryptBlock(&self, block: &[u8; 16]) -> [u8; 16] {
        let mut s = *block;
        for i in 0..16 {
            s[i] ^= self.roundKeys[0][i];
        }
        for round in 1..11 {
            // SubBytes + ShiftRows (state is column-major: s[4*col + row])
            let mut t = [0u8; 16];
            for col in 0..4 {
                for row in 0..4 {
                    t[4 * col + row] = SBOX[s[4 * ((col + row) % 4) + row] as usize];
                }
            }
            if round < 10 {
                for col in 0..4 {
                    let c = [t[4 * col], t[4 * col + 1], t[4 * col + 2], t[4 * col + 3]];
                    let all = c[0] ^ c[1] ^ c[2] ^ c[3];
                    for row in 0..4 {
                        t[4 * col + row] = c[row] ^ all ^ xtime(c[row] ^ c[(row + 1) % 4]);
                    }
                }
            }
            for i in 0..16 {
                s[i] = t[i] ^ self.roundKeys[round][i];
            }
        }
        s
    }
}

/// Multiplication in GF(2^128) with the GCM bit order (SP 800-38D, algorithm 1).
fn gfMul(x: u128, y: u128) -> u128 {
    let mut z = 0u128;
    let mut v = y;
    for i in 0..128 {
        let bit = (x >> (127 - i)) & 1;
        z ^= v & 0u128.wrapping_sub(bit);
        let lsb = v & 1;
        v = (v >> 1) ^ (0xe1u128 << 120 & 0u128.wrapping_sub(lsb));
    }
    z
}

fn ghash(h: u128, aad: &[u8], ct: &[u8]) -> u128 {
    let mut y = 0u128;
    for data in [aad, ct] {
        for chunk in data.chunks(16) {
            let mut b = [0u8; 16];
            b[..chunk.len()].copy_from_slice(chunk);
            y = gfMul(y ^ u128::from_be_bytes(b), h);
        }
    }
    let lens = ((aad.len() as u128 * 8) << 64) | (ct.len() as u128 * 8);
    gfMul(y ^ lens, h)
}

pub struct Gcm {
    aes: Aes128,
    h: u128,
}

impl Gcm {
    pub fn new(key: &[u8; 16]) -> Self {
        let aes = Aes128::new(key);
        let h = u128::from_be_bytes(aes.encryptBlock(&[0u8; 16]));
        Gcm { aes, h }
    }

    fn ctr(&self, nonce: &[u8; 12], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len());
        let mut counter: u32 = 2; // counter 1 is reserved for the tag mask
        for chunk in data.chunks(16) {
            let mut cb = [0u8; 16];
            cb[..12].copy_from_slice(nonce);
            cb[12..].copy_from_slice(&counter.to_be_bytes());
            let ks = self.aes.encryptBlock(&cb);
            out.extend(chunk.iter().zip(ks.iter()).map(|(a, b)| a ^ b));
            counter = counter.wrapping_add(1);
        }
        out
    }

    fn tag(&self, nonce: &[u8; 12], aad: &[u8], ct: &[u8]) -> [u8; 16] {
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(nonce);
        j0[15] = 1;
        let mask = u128::from_be_bytes(self.aes.encryptBlock(&j0));
        (mask ^ ghash(self.h, aad, ct)).to_be_bytes()
    }

    /// Returns ciphertext followed by the 16-byte tag.
    pub fn seal(&self, nonce: &[u8; 12], aad: &[u8], plain: &[u8]) -> Vec<u8> {
        let mut ct = self.ctr(nonce, plain);
        let tag = self.tag(nonce, aad, &ct);
        ct.extend_from_slice(&tag);
        ct
    }

    /// Verifies the trailing tag and returns the plaintext, or None if forged.
    pub fn open(&self, nonce: &[u8; 12], aad: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
        if sealed.len() < 16 {
            return None;
        }
        let (ct, tag) = sealed.split_at(sealed.len() - 16);
        let expect = self.tag(nonce, aad, ct);
        let mut diff = 0u8;
        for (a, b) in expect.iter().zip(tag) {
            diff |= a ^ b;
        }
        if diff != 0 {
            return None;
        }
        Some(self.ctr(nonce, ct))
    }
}
