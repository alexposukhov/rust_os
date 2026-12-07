//! X25519 (RFC 7748) over GF(2^255 - 19), 5 limbs of 51 bits, Montgomery
//! ladder with a constant-time conditional swap.

const MASK: u64 = (1 << 51) - 1;

#[derive(Clone, Copy)]
struct Fe([u64; 5]);

impl Fe {
    const ZERO: Fe = Fe([0; 5]);
    const ONE: Fe = Fe([1, 0, 0, 0, 0]);

    fn fromBytes(b: &[u8; 32]) -> Fe {
        // Read 255 bits (the top bit is ignored per RFC 7748) as 51-bit limbs.
        let mut limbs = [0u64; 5];
        let mut acc: u128 = 0;
        let mut accBits = 0;
        let mut idx = 0;
        for (i, byte) in b.iter().enumerate() {
            let v = if i == 31 { byte & 0x7f } else { *byte };
            acc |= (v as u128) << accBits;
            accBits += 8;
            while accBits >= 51 && idx < 5 {
                limbs[idx] = (acc as u64) & MASK;
                acc >>= 51;
                accBits -= 51;
                idx += 1;
            }
        }
        if idx < 5 {
            limbs[idx] = acc as u64 & MASK;
        }
        Fe(limbs)
    }

    fn carry(mut self) -> Fe {
        for _ in 0..2 {
            let mut c = 0;
            for i in 0..5 {
                self.0[i] += c;
                c = self.0[i] >> 51;
                self.0[i] &= MASK;
            }
            self.0[0] += c * 19;
        }
        self
    }

    fn add(self, o: Fe) -> Fe {
        let mut r = [0u64; 5];
        for i in 0..5 {
            r[i] = self.0[i] + o.0[i];
        }
        Fe(r)
    }

    fn sub(self, o: Fe) -> Fe {
        // Add 2p first so no limb underflows.
        const TWO_P: [u64; 5] = [0xFFFFFFFFFFFDA, 0xFFFFFFFFFFFFE, 0xFFFFFFFFFFFFE, 0xFFFFFFFFFFFFE, 0xFFFFFFFFFFFFE];
        let mut r = [0u64; 5];
        for i in 0..5 {
            r[i] = self.0[i] + TWO_P[i] - o.0[i];
        }
        Fe(r).carry()
    }

    fn mul(self, o: Fe) -> Fe {
        let a = self.0.map(|x| x as u128);
        let b = o.0.map(|x| x as u128);
        let b19 = [b[0], b[1] * 19, b[2] * 19, b[3] * 19, b[4] * 19];
        let mut t = [0u128; 5];
        for i in 0..5 {
            for j in 0..5 {
                // limb i*j lands at i+j; indices >= 5 wrap around times 19
                // (2^255 = 19 mod p), which b19 already holds.
                if i + j < 5 {
                    t[i + j] += a[i] * b[j];
                } else {
                    t[i + j - 5] += a[i] * b19[j];
                }
            }
        }
        let mut r = [0u64; 5];
        let mut c: u128 = 0;
        for i in 0..5 {
            let v = t[i] + c;
            r[i] = (v as u64) & MASK;
            c = v >> 51;
        }
        r[0] += (c as u64) * 19;
        Fe(r).carry()
    }

    fn square(self) -> Fe {
        self.mul(self)
    }

    /// self^(p-2): all ones in bits 0..=254 except bits 2 and 4 (p - 2 = 2^255 - 21).
    fn invert(self) -> Fe {
        let mut r = Fe::ONE;
        for bit in (0..255).rev() {
            r = r.square();
            if bit != 2 && bit != 4 {
                r = r.mul(self);
            }
        }
        r
    }

    fn toBytes(self) -> [u8; 32] {
        let mut h = self.carry().0;
        // q = 1 when h >= p, found by propagating the carry of h + 19.
        let mut q = (h[0] + 19) >> 51;
        for i in 1..5 {
            q = (h[i] + q) >> 51;
        }
        h[0] += 19 * q;
        let mut c = 0;
        for i in 0..5 {
            h[i] += c;
            c = h[i] >> 51;
            h[i] &= MASK;
        }
        let mut out = [0u8; 32];
        let mut acc: u128 = 0;
        let mut accBits = 0;
        let mut pos = 0;
        for limb in h {
            acc |= (limb as u128) << accBits;
            accBits += 51;
            while accBits >= 8 && pos < 32 {
                out[pos] = acc as u8;
                acc >>= 8;
                accBits -= 8;
                pos += 1;
            }
        }
        if pos < 32 {
            out[pos] = acc as u8;
        }
        out
    }
}

fn cswap(swap: u64, a: &mut Fe, b: &mut Fe) {
    let mask = 0u64.wrapping_sub(swap);
    for i in 0..5 {
        let t = mask & (a.0[i] ^ b.0[i]);
        a.0[i] ^= t;
        b.0[i] ^= t;
    }
}

/// Scalar multiplication: `scalar` (clamped here) times the point with u-coordinate `u`.
pub fn x25519(scalar: &[u8; 32], u: &[u8; 32]) -> [u8; 32] {
    let mut k = *scalar;
    k[0] &= 248;
    k[31] &= 127;
    k[31] |= 64;
    let x1 = Fe::fromBytes(u);
    let (mut x2, mut z2, mut x3, mut z3) = (Fe::ONE, Fe::ZERO, x1, Fe::ONE);
    let a24 = Fe([121665, 0, 0, 0, 0]);
    let mut swap = 0u64;
    for t in (0..255).rev() {
        let kt = ((k[t / 8] >> (t % 8)) & 1) as u64;
        swap ^= kt;
        cswap(swap, &mut x2, &mut x3);
        cswap(swap, &mut z2, &mut z3);
        swap = kt;
        let a = x2.add(z2);
        let aa = a.square();
        let b = x2.sub(z2);
        let bb = b.square();
        let e = aa.sub(bb);
        let c = x3.add(z3);
        let d = x3.sub(z3);
        let da = d.mul(a);
        let cb = c.mul(b);
        x3 = da.add(cb).square();
        z3 = x1.mul(da.sub(cb).square());
        x2 = aa.mul(bb);
        z2 = e.mul(aa.add(a24.mul(e)));
    }
    cswap(swap, &mut x2, &mut x3);
    cswap(swap, &mut z2, &mut z3);
    x2.mul(z2.invert()).toBytes()
}

pub const BASE_POINT: [u8; 32] = {
    let mut b = [0u8; 32];
    b[0] = 9;
    b
};
