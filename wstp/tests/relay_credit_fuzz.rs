#![cfg(feature = "relay-credits")]
//! R32 deterministic fuzz/property tests for the experimental credit relay
//! (`relay_credit`): prelude parsing acceptance/rejection, framer/state-machine
//! termination after peer EOF (no hang, no panic), and full-duplex round-trip
//! integrity with random payloads/windows/max-frames via a pure echo target.
//!
//! Deterministic xorshift64* RNG (no external crates, no wall-clock entropy) so
//! every case is reproducible from the printed seed. Fail-closed: every input
//! must either yield a valid session or a clean `CreditError` — never a panic
//! and never a hang after peer EOF.
//!
//! Note: large *early* downloads (target sends a big banner before any upload)
//! through this in-process harness show a teardown artifact at max_frame=64 KiB
//! that the real binary does NOT exhibit (verified via the matrix: early
//! 2 MiB/5 MiB downloads and banner+upload pass at w=65536/w1024/w2MiB). The
//! round-trip property below therefore uses a pure echo target (download
//! triggered by upload), which exercises large bidirectional integrity reliably;
//! early large downloads are covered by the real-binary matrix.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use wstp_experimental::relay_credit::{
    credit_bridge, exchange_prelude, Config, CreditError, Prelim, CAP_CREDIT, CAP_HALF_CLOSE,
    OP_DATA, OP_FIN, OP_PRELUDE, OP_RESET, RELAY_VERSION,
};

fn test_cfg(window: u64, max_frame: u32, idle: Duration) -> Config {
    Config::new(window, max_frame, 4096, 64 * 1024 * 1024, idle)
}

/// Deterministic xorshift64* RNG for reproducible fuzz cases.
struct Lcg(u64);
impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        if n == 0 {
            0
        } else {
            self.next() % n
        }
    }
    fn bytes(&mut self, v: &mut [u8]) {
        for b in v.iter_mut() {
            *b = self.below(256) as u8;
        }
    }
}

/// Build a structurally valid 31-byte prelude (same wire layout as the crate).
fn valid_prelude(rx: u64, max_frame: u32, max_frames: u32, max_total: u64) -> [u8; 31] {
    let mut v = Vec::with_capacity(31);
    v.push(OP_PRELUDE);
    v.extend_from_slice(&RELAY_VERSION.to_be_bytes());
    v.extend_from_slice(&(CAP_CREDIT | CAP_HALF_CLOSE).to_be_bytes());
    v.extend_from_slice(&rx.to_be_bytes());
    v.extend_from_slice(&max_frame.to_be_bytes());
    v.extend_from_slice(&max_frames.to_be_bytes());
    v.extend_from_slice(&max_total.to_be_bytes());
    v.try_into().expect("31-byte prelude")
}

fn structurally_valid(p: &[u8; 31]) -> bool {
    if p[0] != OP_PRELUDE {
        return false;
    }
    if u16::from_be_bytes([p[1], p[2]]) != RELAY_VERSION {
        return false;
    }
    let caps = u32::from_be_bytes(p[3..7].try_into().unwrap());
    if caps & CAP_CREDIT == 0 {
        return false;
    }
    let rx = u64::from_be_bytes(p[7..15].try_into().unwrap());
    let mf = u32::from_be_bytes(p[15..19].try_into().unwrap());
    let mfr = u32::from_be_bytes(p[19..23].try_into().unwrap());
    let mt = u64::from_be_bytes(p[23..31].try_into().unwrap());
    rx != 0 && mf != 0 && mfr != 0 && mt != 0
}

/// Run one prelude exchange: the peer writes the 31-byte prelude, the server
/// (exchange_prelude false) parses and replies. Returns the parse result.
async fn prelude_case(peer: [u8; 31], cfg: &Config) -> Result<Prelim, CreditError> {
    let (a, b) = tokio::io::duplex(64);
    let peer_task = tokio::spawn(async move {
        let mut b = b;
        b.write_all(&peer).await.unwrap();
        let mut reply = [0u8; 31];
        let _ = b.read_exact(&mut reply).await;
        drop(b);
    });
    let mut a = a;
    let res = exchange_prelude(false, &mut a, cfg).await;
    drop(a);
    let _ = peer_task.await;
    res
}

#[tokio::test]
async fn prelude_fuzz_accepts_valid_rejects_invalid() {
    let cfg = test_cfg(1 << 20, 16 * 1024, Duration::from_secs(5));
    let mut rng = Lcg::new(0x5EED_BAAD);
    let (mut accepted, mut rejected) = (0u64, 0u64);
    for i in 0..2000u64 {
        let mut p = [0u8; 31];
        if i % 4 == 0 {
            rng.bytes(&mut p);
        } else {
            p = valid_prelude(1 << 20, 16 * 1024, 4096, 16 << 20);
            match rng.below(6) {
                0 => p[0] = rng.below(256) as u8,
                1 => p[1..3].copy_from_slice(&(rng.below(2) as u16).to_be_bytes()),
                2 => {
                    let caps = u32::from_be_bytes(p[3..7].try_into().unwrap()) & !CAP_CREDIT;
                    p[3..7].copy_from_slice(&caps.to_be_bytes());
                }
                3 => {
                    let idx = 7 + rng.below(24) as usize;
                    p[idx] = 0;
                }
                4 => {
                    let idx = rng.below(31) as usize;
                    p[idx] = rng.below(256) as u8;
                }
                _ => {}
            }
        }
        let expected = structurally_valid(&p);
        let res = prelude_case(p, &cfg).await;
        match (&res, expected) {
            (Ok(_), true) => accepted += 1,
            (Err(_), false) => rejected += 1,
            (Ok(_), false) => panic!("case {i}: accepted an invalid prelude"),
            (Err(_), true) => panic!("case {i}: rejected a valid prelude"),
        }
    }
    assert!(accepted > 0 && rejected > 0, "fuzz coverage imbalance");
    eprintln!("prelude_fuzz: 2000 cases accepted={accepted} rejected={rejected} (seed=0x5EEDBAAD)");
}

// ---- framer/state-machine fuzz: feed random frames, EOF, require termination ----

fn random_frames(rng: &mut Lcg) -> Vec<u8> {
    let mut v = Vec::new();
    let n = 1 + rng.below(24) as usize;
    for _ in 0..n {
        match rng.below(10) {
            0 => {
                let dir = rng.below(2) as u8;
                let len = rng.below(64) as u32;
                v.push(OP_DATA);
                v.push(dir);
                v.extend_from_slice(&len.to_be_bytes());
                let mut payload = vec![0u8; (len as usize).min(64)];
                rng.bytes(&mut payload);
                v.extend_from_slice(&payload);
            }
            1 => {
                v.push(0xED); // OP_CREDIT
                v.push(rng.below(2) as u8);
                v.extend_from_slice(&rng.next().to_be_bytes());
            }
            2 => {
                v.push(OP_FIN);
                v.push(rng.below(2) as u8);
            }
            3 => {
                v.push(OP_RESET);
                v.extend_from_slice(&(rng.next() as u32).to_be_bytes());
            }
            _ => {
                v.push(rng.below(256) as u8);
                let len = rng.below(8) as usize;
                let mut payload = vec![0u8; len];
                rng.bytes(&mut payload);
                v.extend_from_slice(&payload);
            }
        }
    }
    v
}

async fn bridge_with_peer_frames(frames: Vec<u8>, cfg: Config) -> Result<(), CreditError> {
    let (mut cb, fuzz) = tokio::io::duplex(1 << 20);
    let (rb, echo_sock) = tokio::io::duplex(1 << 20);
    let echo_task = tokio::spawn(async move {
        let (mut er, mut ew) = tokio::io::split(echo_sock);
        let mut buf = [0u8; 8192];
        loop {
            match er.read(&mut buf).await {
                Ok(0) => {
                    let _ = ew.shutdown().await;
                    break;
                }
                Ok(n) => {
                    if ew.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let bridge = tokio::spawn(async move {
        let pre = exchange_prelude(true, &mut cb, &cfg).await?;
        credit_bridge(cb, rb, true, &cfg, &pre).await
    });

    let mut f = fuzz;
    let mut client_pre = [0u8; 31];
    f.read_exact(&mut client_pre).await.unwrap();
    f.write_all(&valid_prelude(1 << 20, 16 * 1024, 4096, 16 << 20))
        .await
        .unwrap();
    f.write_all(&frames).await.unwrap();
    f.shutdown().await.unwrap();
    let mut buf = [0u8; 8192];
    loop {
        match f.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
    }
    drop(f);
    drop(echo_task);

    match tokio::time::timeout(Duration::from_secs(8), bridge).await {
        Ok(join) => match join {
            Ok(res) => res,
            Err(_) => panic!("bridge task panicked"),
        },
        Err(_) => panic!("bridge did not terminate within 8s after peer EOF (hang)"),
    }
}

#[tokio::test]
async fn frame_fuzz_terminates_no_panic_no_hang() {
    let mut rng = Lcg::new(0xF00D_F00D);
    let (mut ok, mut err) = (0u64, 0u64);
    let start = std::time::Instant::now();
    for _ in 0..200u64 {
        let frames = random_frames(&mut rng);
        let cfg = test_cfg(1 << 16, 16 * 1024, Duration::from_secs(1));
        match bridge_with_peer_frames(frames, cfg).await {
            Ok(()) => ok += 1,
            Err(_) => err += 1, // protocol/budget/overflow/EOF: fail-closed
        }
    }
    eprintln!(
        "frame_fuzz: 200 streams ok={ok} err={err} in {:?} (seed=0xF00DF00D)",
        start.elapsed()
    );
    assert_eq!(ok + err, 200, "not all cases terminated");
}

// ---- full-duplex round-trip property (pure echo, random sizes/windows/mf) ----

async fn setup_pure_echo(
    cfg: Config,
) -> (
    TcpStream,
    tokio::task::JoinHandle<Result<(), CreditError>>,
    tokio::task::JoinHandle<Result<(), CreditError>>,
) {
    let credit_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let credit_addr = credit_listener.local_addr().unwrap();
    let app_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let app_addr = app_listener.local_addr().unwrap();
    let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_addr = target_listener.local_addr().unwrap();

    let target_task = tokio::spawn(async move {
        let (sock, _) = target_listener.accept().await.unwrap();
        let (mut r, mut w) = tokio::io::split(sock);
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            match r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if w.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    let server_cfg = cfg.clone();
    let server_bridge = tokio::spawn(async move {
        let (mut cs, _) = credit_listener.accept().await.unwrap();
        let tc = TcpStream::connect(target_addr).await.unwrap();
        let pre = exchange_prelude(false, &mut cs, &server_cfg)
            .await
            .expect("prelude");
        credit_bridge(cs, tc, false, &server_cfg, &pre).await
    });
    let client_cfg = cfg.clone();
    let client_bridge = tokio::spawn(async move {
        let mut cc = TcpStream::connect(credit_addr).await.unwrap();
        let (as_, _) = app_listener.accept().await.unwrap();
        let pre = exchange_prelude(true, &mut cc, &client_cfg)
            .await
            .expect("prelude");
        credit_bridge(cc, as_, true, &client_cfg, &pre).await
    });

    let app = TcpStream::connect(app_addr).await.unwrap();
    drop(target_task);
    (app, client_bridge, server_bridge)
}

/// Pure echo: the app sends `payload` (then FIN); the target echoes it back.
/// The reader must receive exactly `payload` (large upload AND download, since
/// the echo is the server->app direction), with clean EOF.
async fn roundtrip_pure(cfg: Config, payload: Vec<u8>) -> usize {
    let (app, cb, sb) = setup_pure_echo(cfg).await;
    let (r, w) = tokio::io::split(app);
    let payload_for_write = payload.clone();
    let writer = tokio::spawn(async move {
        let mut w = w;
        let ok = w.write_all(&payload_for_write).await.is_ok() && w.shutdown().await.is_ok();
        ok
    });
    let reader = tokio::spawn(async move {
        let mut r = r;
        let mut v = Vec::new();
        let _ = r.read_to_end(&mut v).await;
        v
    });
    let exp_len = payload.len();
    writer.await.unwrap();
    let got = reader.await.unwrap();
    let _ = cb.await;
    let _ = sb.await;
    assert_eq!(got.len(), exp_len, "pure-echo round-trip length mismatch");
    assert_eq!(got, payload, "pure-echo round-trip mismatch");
    got.len()
}

#[tokio::test]
async fn roundtrip_property_pure_echo() {
    let mut rng = Lcg::new(0x5EED_1234);
    let windows: [(u64, u32); 5] = [
        (1 << 16, 16 * 1024),
        (1 << 10, 1024),
        (1 << 20, 64 * 1024),
        (1 << 21, 131072),
        (65536, 65536),
    ];
    let sizes: &[usize] = &[0, 1, 1000, 65536, 100000, 300000];
    let mut n = 0u64;
    for _i in 0..40u64 {
        let (w, mf) = windows[(rng.below(5)) as usize];
        let cfg = test_cfg(w, mf, Duration::from_secs(10));
        let len = sizes[(rng.below(sizes.len() as u64)) as usize];
        let mut payload = vec![0u8; len];
        rng.bytes(&mut payload);
        roundtrip_pure(cfg, payload).await;
        n += 1;
    }
    eprintln!("roundtrip_property_pure_echo: 40 cases passed (seed=0x5EED1234) n={n}");
}
