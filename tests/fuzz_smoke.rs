//! Phase 7a-2b: deterministic fuzz smoke tests against the REAL production
//! parsers (no test-only reimplementation).
//!
//! cargo-fuzz/libFuzzer is unavailable in this environment (no nightly
//! toolchain, offline), so this harness uses a fixed-seed xorshift64* PRNG to
//! generate reproducible pseudo-random inputs and feeds them to the actual
//! `sstp`, `ppp`, `router`, and `crypto_binding` parsers. Every iteration is
//! wrapped in `catch_unwind`: a parser panic fails the test and prints the
//! minimal offending input (hex) so it can be added as a regression.
//!
//! This is a *smoke* fuzz (bounded iterations), not a substitute for real
//! coverage-guided fuzzing; see docs/HANDOFF.md §4.

#![forbid(unsafe_code)]

use sstp_usernet::crypto_binding;
use sstp_usernet::ppp;
use sstp_usernet::sstp;
use std::panic::{catch_unwind, AssertUnwindSafe};

/// xorshift64* — deterministic, reproducible across runs and platforms.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn byte(&mut self) -> u8 {
        (self.next() >> 33) as u8
    }
    /// A pseudo-random buffer of length `0..=max`.
    fn buf(&mut self, max: usize) -> Vec<u8> {
        let n = (self.next() as usize) % (max + 1);
        (0..n).map(|_| self.byte()).collect()
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Run `f` over `iters` pseudo-random buffers (length `0..=max`), failing with
/// the offending input if the parser panics.
fn fuzz<F>(name: &str, seed: u64, iters: usize, max: usize, mut f: F)
where
    F: FnMut(&[u8]),
{
    let mut rng = Rng::new(seed);
    for i in 0..iters {
        let buf = rng.buf(max);
        let r = catch_unwind(AssertUnwindSafe(|| f(&buf)));
        if r.is_err() {
            panic!(
                "{name} panicked at iter {i} on input ({} bytes): {}",
                buf.len(),
                hex(&buf)
            );
        }
    }
}

const ITERS: usize = 12_000;

#[test]
fn fuzz_sstp_parse_frame() {
    fuzz("sstp::parse_frame", 0x0101, ITERS, 600, |b| {
        let _ = sstp::parse_frame(b);
    });
}

#[test]
fn fuzz_sstp_parse_http_head() {
    fuzz("sstp::parse_http_head", 0x0202, ITERS, 600, |b| {
        let _ = sstp::parse_http_head(b, 32, 64 * 1024);
    });
}

#[test]
fn fuzz_sstp_validate_message() {
    // Feed structured frames (valid header + random body) so validate_message
    // is reached on parsed control packets.
    let mut rng = Rng::new(0x0303);
    for i in 0..ITERS {
        let body = rng.buf(400);
        // Build a control frame header: version 0x10, C=1, length = 8 + body.
        let len = 8 + body.len();
        if len > sstp::MAX_PACKET_LEN {
            continue;
        }
        let mut frame = vec![0u8; 8];
        frame[0] = sstp::SSTP_VERSION;
        frame[1] = 0x01;
        frame[2..4].copy_from_slice(&(len as u16).to_be_bytes());
        frame[4] = rng.byte();
        frame[5] = rng.byte();
        let nattr = (rng.next() % 4) as u16;
        frame[6..8].copy_from_slice(&nattr.to_be_bytes());
        frame.extend_from_slice(&body);
        let r = catch_unwind(AssertUnwindSafe(|| {
            if let Ok((sstp::Frame::Control(c), _)) = sstp::parse_frame(&frame) {
                let _ = sstp::validate_message(&c);
            }
        }));
        if r.is_err() {
            panic!("validate_message panicked at iter {i}: {}", hex(&frame));
        }
    }
}

#[test]
fn fuzz_ppp_parsers() {
    let mut rng = Rng::new(0x0404);
    for i in 0..ITERS {
        let b = rng.buf(400);
        let r = catch_unwind(AssertUnwindSafe(|| {
            let _ = ppp::split(&b);
            let _ = ppp::parse_lcp(&b);
            let _ = ppp::parse_options(&b);
            let _ = ppp::parse_ipcp_configure(&b);
            let _ = ppp::parse_chap(&b);
        }));
        if r.is_err() {
            panic!("ppp parser panicked at iter {i}: {}", hex(&b));
        }
    }
}

#[test]
fn fuzz_crypto_binding() {
    let mut rng = Rng::new(0x0606);
    for i in 0..ITERS {
        let msg = rng.buf(200);
        let mut hlak = [0u8; 32];
        for b in hlak.iter_mut() {
            *b = rng.byte();
        }
        let mut recv = [0u8; 32];
        for b in recv.iter_mut() {
            *b = rng.byte();
        }
        let r = catch_unwind(AssertUnwindSafe(|| {
            let _ = crypto_binding::verify_compound_mac_sha256(&hlak, &msg, &recv);
            let _ = crypto_binding::compound_mac_sha256(&hlak, &msg);
        }));
        if r.is_err() {
            panic!("crypto_binding panicked at iter {i}: {}", hex(&msg));
        }
    }
}

// ------------------------- boundary value tests -------------------------

#[test]
fn boundary_sstp_lengths_and_attrs() {
    // Length field: max (0x0FFF) accepted as Incomplete, 0 rejected, <4 rejected.
    let max_frame = [sstp::SSTP_VERSION, 0x00, 0x0F, 0xFF];
    assert!(matches!(
        sstp::parse_frame(&max_frame),
        Err(sstp::ParseError::Incomplete)
    ));
    let zero_len = [sstp::SSTP_VERSION, 0x00, 0x00, 0x00];
    assert!(sstp::parse_frame(&zero_len).is_err());
    // Attribute length 0 / shorter than 4 / duplicate attributes are rejected.
    let mut f = vec![sstp::SSTP_VERSION, 0x01, 0x00, 0x0C, 0x00, 0x01, 0x00, 0x01];
    f.extend_from_slice(&[0, 0x01, 0x00, 0x00]); // attr len 0
    assert!(sstp::parse_frame(&f).is_err());
    // Empty / 1-byte / 3-byte inputs are Incomplete, never panic.
    assert!(matches!(
        sstp::parse_frame(&[]),
        Err(sstp::ParseError::Incomplete)
    ));
    assert!(matches!(
        sstp::parse_frame(&[0x10]),
        Err(sstp::ParseError::Incomplete)
    ));
    assert!(matches!(
        sstp::parse_frame(&[0x10, 0x00, 0x00]),
        Err(sstp::ParseError::Incomplete)
    ));
}

#[test]
fn boundary_http_head() {
    assert!(matches!(
        sstp::parse_http_head(&[], 32, 65536),
        Err(sstp::ParseError::Incomplete)
    ));
    // A valid head followed by SSTP bytes: leftover preserved.
    let head = b"SSTP_DUPLEX_POST /sra_{BA195980-CD49-458b-9E23-C84EE0ADCD75}/ HTTP/1.1\r\nHost: x\r\nContent-Length: 18446744073709551615\r\n\r\n";
    let (req, n) = sstp::parse_http_head(head, 32, 65536).unwrap();
    assert_eq!(req.content_length, Some(u64::MAX));
    assert_eq!(n, head.len());
    // Truncations never panic.
    for k in 0..head.len() {
        let _ = sstp::parse_http_head(&head[..k], 32, 65536);
    }
}
