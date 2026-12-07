//! Cryptographic primitives for TLS 1.2, written from scratch (FIPS 180-4,
//! FIPS 197, NIST SP 800-38D, RFC 7748, RFC 2104). Pure safe Rust, no tables
//! indexed by secret data except the AES S-box (see aes.rs for the caveat).
//!
//! Design decision: only what the single cipher suite
//! TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256 needs - SHA-256/HMAC, AES-128-GCM and
//! X25519. These files only use `core` and `Vec`, so they are also unit-tested
//! on the host against the published test vectors.

pub mod aes;
pub mod random;
pub mod sha256;
pub mod x25519;
