//! Real UDP/VXLAN underlay for one explicit managed L2 port (review
//! 8289251789 C, AGENTS.md §15.3).
//!
//! The connector owns a pre-bound ordinary UDP socket and one exclusive
//! `VxlansPortHandle` split into ingress/egress halves. Ingress datagrams
//! are validated (fixed peer IP, RFC 7348 I/VNI/reserved/length, underlay
//! MTU) and delivered to the Core; egress frames from the Core are sent back
//! to the configured peer SocketAddr. The peer port is explicit in the
//! config (4789 by convention); ingress source IP must equal the configured
//! peer IP, and the source port is not fixed because the sender's ephemeral
//! port is not knowable by the receiver. No TUN/NIC/raw socket, no VTEP
//! discovery, no L3 uplink, and no new privileges. The underlay is IPv4
//! only. The config is enabled only through `[l2_vxlan]` and is validated
//! against `[l2_lifecycle]`'s explicit VNI/port/role.
//!
//! Semantic correspondence with the shared codec / OpenBSD `if_vxlan.c`:
//! the outer header layout, mandatory I flag, 24-bit VNI and length rules are
//! the same as `vxlan::encapsulate_eth_vxlan` / `vxlan::parse_eth_vxlan`
//! (the single generic implementation used by the adapter and every raw
//! path). This connector consumes the outer frames produced by that shared
//! adapter codec and validates the UDP/VXLAN boundary before the Core; it
//! does not encapsulate/decapsulate a second time or build a tunnel-MAC FDB.
//! The peer VTEP is fixed (no discovery), the ingress source IP is pinned to
//! the configured peer, and the source port is not fixed because the sender's
//! ephemeral port is not knowable. RFC 7348/OpenBSD ignore reserved bits on
//! receive; this receiver deliberately requires zero reserved bits (kept
//! strict, no validation relaxation in this pass) while the sender's shared
//! codec always writes zero.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};

use crate::config::ResolvedL2Vxlan;
use crate::l2_runtime::{L2RuntimeError, PortSendError, VxlansEgress, VxlansIngress};

/// VXLAN header: flags(1) + reserved(3) + VNI(3) + reserved(1).
const VXLAN_HEADER_LEN: usize = 8;
/// IPv4 (20) + UDP (8) + VXLAN (8) overhead before the inner Ethernet frame.
const UNDERLAY_OVERHEAD: usize = 36;
/// Bounded queue between the UDP reader and the Core ingress adapter.
const INGRESS_CHANNEL_CAP: usize = 64;

/// Errors that stop startup/underlay setup. Runtime socket errors after the
/// socket is bound are counted in [`L2VxlanStats`] and detach the port; they
/// do not stop the server.
#[derive(Debug)]
pub enum L2VxlanError {
    Bind(std::io::Error),
    Join(tokio::task::JoinError),
}

impl std::fmt::Display for L2VxlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            L2VxlanError::Bind(e) => write!(f, "l2_vxlan bind: {e}"),
            L2VxlanError::Join(e) => write!(f, "l2_vxlan task join: {e}"),
        }
    }
}

impl std::error::Error for L2VxlanError {}

/// Non-payload counters for one L2 VXLAN underlay. All counters are
/// monotonic; no frame payload or prefix is logged.
#[derive(Debug, Default)]
pub struct L2VxlanStats {
    rx_frames: AtomicU64,
    rx_received: AtomicU64,
    core_enqueued: AtomicU64,
    core_full: AtomicU64,
    core_dropped: AtomicU64,
    tx_frames: AtomicU64,
    source_mismatch: AtomicU64,
    vni_mismatch: AtomicU64,
    malformed: AtomicU64,
    oversize: AtomicU64,
    ingress_full: AtomicU64,
    tx_errors: AtomicU64,
    truncated: AtomicU64,
    rx_errors: AtomicU64,
    drained_egress: AtomicU64,
    release_closed: AtomicBool,
}

impl L2VxlanStats {
    pub fn rx_frames(&self) -> u64 {
        self.rx_frames.load(Ordering::Relaxed)
    }
    pub fn rx_received(&self) -> u64 {
        self.rx_received.load(Ordering::Relaxed)
    }
    pub fn core_enqueued(&self) -> u64 {
        self.core_enqueued.load(Ordering::Relaxed)
    }
    pub fn core_full(&self) -> u64 {
        self.core_full.load(Ordering::Relaxed)
    }
    pub fn core_dropped(&self) -> u64 {
        self.core_dropped.load(Ordering::Relaxed)
    }
    pub fn tx_frames(&self) -> u64 {
        self.tx_frames.load(Ordering::Relaxed)
    }
    pub fn source_mismatch(&self) -> u64 {
        self.source_mismatch.load(Ordering::Relaxed)
    }
    pub fn vni_mismatch(&self) -> u64 {
        self.vni_mismatch.load(Ordering::Relaxed)
    }
    pub fn malformed(&self) -> u64 {
        self.malformed.load(Ordering::Relaxed)
    }
    pub fn oversize(&self) -> u64 {
        self.oversize.load(Ordering::Relaxed)
    }
    pub fn ingress_full(&self) -> u64 {
        self.ingress_full.load(Ordering::Relaxed)
    }
    pub fn tx_errors(&self) -> u64 {
        self.tx_errors.load(Ordering::Relaxed)
    }
    pub fn truncated(&self) -> u64 {
        self.truncated.load(Ordering::Relaxed)
    }
    pub fn rx_errors(&self) -> u64 {
        self.rx_errors.load(Ordering::Relaxed)
    }
    pub fn drained_egress(&self) -> u64 {
        self.drained_egress.load(Ordering::Relaxed)
    }
    pub fn release_closed(&self) -> bool {
        self.release_closed.load(Ordering::Relaxed)
    }

    fn note(&self, field: &AtomicU64, n: u64) {
        field.fetch_add(n, Ordering::Relaxed);
    }
}

/// Bind the configured UDP underlay. `serve` calls this before starting the
/// connector so an explicit bind failure aborts startup (fail closed).
pub async fn bind_l2_vxlan(cfg: &ResolvedL2Vxlan) -> Result<UdpSocket, L2VxlanError> {
    UdpSocket::bind(cfg.bind).await.map_err(L2VxlanError::Bind)
}

/// Read the 24-bit VNI from an RFC 7348 outer header without treating a
/// mismatched VNI as a generic malformed frame.
fn outer_vni(frame: &[u8]) -> Option<u32> {
    if frame.len() < 8 {
        return None;
    }
    Some(u32::from_be_bytes([0, frame[4], frame[5], frame[6]]) & 0x00FF_FFFF)
}

/// Validate an RFC 7348 outer VXLAN frame: fixed I flag, zero reserved bytes,
/// matching 24-bit VNI, and an inner Ethernet frame within the underlay MTU
/// budget. The inner frame is not re-parsed as IP here; the Core owns that.
fn valid_outer(frame: &[u8], vni: u32, max_inner_eth: usize) -> bool {
    if frame.len() < VXLAN_HEADER_LEN + 14 {
        return false;
    }
    if frame[0] != 0x08 {
        return false;
    }
    if frame[1] != 0 || frame[2] != 0 || frame[3] != 0 || frame[7] != 0 {
        return false;
    }
    let outer_vni = u32::from_be_bytes([0, frame[4], frame[5], frame[6]]) & 0x00FF_FFFF;
    if outer_vni != vni {
        return false;
    }
    let inner_len = frame.len() - VXLAN_HEADER_LEN;
    inner_len >= 14 && inner_len <= max_inner_eth
}

/// UDP reader: fixed peer/source port, VNI/MTU/format validation, then a
/// bounded handoff to the Core ingress adapter. Kernel socket errors are
/// counted and stop only this underlay (the caller detaches the port).
async fn rx_loop(
    sock: Arc<UdpSocket>,
    tx: mpsc::Sender<Vec<u8>>,
    peer: SocketAddr,
    cfg: ResolvedL2Vxlan,
    mut stop_rx: watch::Receiver<bool>,
    stop: watch::Sender<bool>,
    stats: Arc<L2VxlanStats>,
) {
    let max_udp = cfg.underlay_mtu.saturating_sub(20);
    let max_inner_eth = cfg.underlay_mtu.saturating_sub(UNDERLAY_OVERHEAD);
    // A stop that arrived before this reader subscribed (immediate startup
    // failure/cleanup) must not wait for a future `changed()` that never
    // comes; check the current value first so the port is released promptly.
    if *stop_rx.borrow() {
        return;
    }
    let mut buf = vec![0u8; cfg.underlay_mtu.saturating_add(64)];
    loop {
        tokio::select! {
            _ = stop_rx.changed() => break,
            res = sock.recv_from(&mut buf) => match res {
                Ok((len, src)) => {
                    if src.ip() != peer.ip() {
                        stats.note(&stats.source_mismatch, 1);
                        continue;
                    }
                    if len > max_udp {
                        stats.note(&stats.oversize, 1);
                        continue;
                    }
                    let frame = buf[..len].to_vec();
                    let Some(vni) = outer_vni(&frame) else {
                        stats.note(&stats.malformed, 1);
                        continue;
                    };
                    if vni != cfg.vni {
                        stats.note(&stats.vni_mismatch, 1);
                        continue;
                    }
                    if !valid_outer(&frame, cfg.vni, max_inner_eth) {
                        stats.note(&stats.malformed, 1);
                        continue;
                    }
                    stats.note(&stats.rx_received, 1);
                    match tx.try_send(frame) {
                        Ok(()) => stats.note(&stats.rx_frames, 1),
                        Err(mpsc::error::TrySendError::Full(_)) => {
                            stats.note(&stats.ingress_full, 1)
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => break,
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    stats.note(&stats.rx_errors, 1);
                    let _ = stop.send(true);
                    break;
                }
            },
        }
    }
}

/// Main loop: deliver validated ingress frames to the Core and send Core
/// egress frames to the fixed peer. On exit it drains queued egress, releases
/// the ingress lease (detach + reclaim), and reports the counters.
async fn run_main(
    ingress: VxlansIngress,
    mut egress: VxlansEgress,
    sock: Arc<UdpSocket>,
    cfg: ResolvedL2Vxlan,
    stop: &mut watch::Receiver<bool>,
    rx_rx: &mut mpsc::Receiver<Vec<u8>>,
    stats: Arc<L2VxlanStats>,
) {
    let max_inner_eth = cfg.underlay_mtu.saturating_sub(UNDERLAY_OVERHEAD);
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            maybe = rx_rx.recv() => match maybe {
                Some(frame) => match ingress.try_send(frame) {
                    Ok(()) => stats.note(&stats.core_enqueued, 1),
                    Err(PortSendError::Full(f)) => {
                        stats.note(&stats.core_full, 1);
                        stats.note(&stats.core_dropped, 1);
                        drop(f);
                    }
                    Err(PortSendError::Closed(f)) => {
                        stats.note(&stats.core_dropped, 1);
                        drop(f);
                        break;
                    }
                    Err(PortSendError::Oversized { .. }) => {
                        stats.note(&stats.core_dropped, 1);
                    }
                },
                None => break, // UDP reader ended.
            },
            maybe = egress.recv() => match maybe {
                Some(outer) => {
                    if !valid_outer(&outer, cfg.vni, max_inner_eth) {
                        stats.note(&stats.malformed, 1);
                        continue;
                    }
                    let send = sock.send_to(&outer, cfg.peer);
                    tokio::pin!(send);
                    let result = tokio::select! {
                        _ = stop.changed() => break,
                        res = &mut send => res,
                    };
                    match result {
                        Ok(n) if n == outer.len() => {
                            stats.note(&stats.tx_frames, 1)
                        }
                        Ok(_) => stats.note(&stats.truncated, 1),
                        Err(_) => stats.note(&stats.tx_errors, 1),
                    }
                }
                None => break, // port released/closed by the runtime.
            },
        }
    }
    stats.note(&stats.drained_egress, egress.drain() as u64);
    match ingress.release().await {
        Ok(_) => {}
        Err(L2RuntimeError::Closed) => {
            stats.release_closed.store(true, Ordering::Relaxed);
        }
        Err(e) => {
            tracing::warn!("l2_vxlan: port release failed: {e}");
            stats.release_closed.store(true, Ordering::Relaxed);
        }
    }
}

/// Abort the UDP reader if the parent future is dropped, timed out or
/// aborted before the normal stop/join path. On normal completion the
/// caller takes the handle and awaits it, so the guard does not abort a
/// task that already finished.
struct RxGuard(Option<tokio::task::JoinHandle<()>>);

impl Drop for RxGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

/// Run one real L2 VXLAN underlay over an already-bound UDP socket. The socket
/// is bound by `bind_l2_vxlan` before this call so a startup bind failure is
/// returned to `serve` (fail closed). On normal stop/release the port is
/// detached and the queues reclaimed; runtime socket errors after start are
/// counted and detach only this underlay, not the server.
pub async fn run_l2_vxlan(
    sock: UdpSocket,
    ingress: VxlansIngress,
    mut egress: VxlansEgress,
    cfg: ResolvedL2Vxlan,
    stop: watch::Sender<bool>,
) -> Result<Arc<L2VxlanStats>, L2VxlanError> {
    let sock = Arc::new(sock);
    let stats = Arc::new(L2VxlanStats::default());
    let mut stop_rx = stop.subscribe();

    // A stop already set before the reader was spawned (immediate server
    // shutdown/rebind) must still release the port and drain egress instead
    // of waiting for a future `changed()` that never comes.
    if *stop_rx.borrow() {
        let _ = stop.send(true);
        stats.note(&stats.drained_egress, egress.drain() as u64);
        match ingress.release().await {
            Ok(_) => {}
            Err(L2RuntimeError::Closed) => {
                stats.release_closed.store(true, Ordering::Relaxed);
            }
            Err(e) => {
                tracing::warn!("l2_vxlan: port release failed: {e}");
                stats.release_closed.store(true, Ordering::Relaxed);
            }
        }
        return Ok(stats);
    }

    let rx_stop_rx = stop.subscribe();
    let (tx, mut rx_rx) = mpsc::channel::<Vec<u8>>(INGRESS_CHANNEL_CAP);
    let rx_stop = stop.clone();
    let rx_sock = Arc::clone(&sock);
    let rx_stats = Arc::clone(&stats);
    let cfg_rx = cfg.clone();
    let rx_task = tokio::spawn(async move {
        rx_loop(
            rx_sock,
            tx,
            cfg_rx.peer,
            cfg_rx,
            rx_stop_rx,
            rx_stop,
            rx_stats,
        )
        .await
    });
    let mut rx_guard = RxGuard(Some(rx_task));

    run_main(
        ingress,
        egress,
        Arc::clone(&sock),
        cfg,
        &mut stop_rx,
        &mut rx_rx,
        Arc::clone(&stats),
    )
    .await;

    // Ask the reader to exit even if the main loop left for another reason,
    // then reap it. The runtime port is already released by run_main.
    let _ = stop.send(true);
    let handle = rx_guard.0.take().expect("rx task armed");
    if let Err(e) = handle.await {
        return Err(L2VxlanError::Join(e));
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::{valid_outer, VXLAN_HEADER_LEN};

    fn outer(vni: u32, inner_len: usize, flags: u8, reserved: u8) -> Vec<u8> {
        let mut f = vec![0u8; VXLAN_HEADER_LEN + inner_len];
        f[0] = flags;
        f[1] = 0;
        f[2] = 0;
        f[3] = reserved;
        f[4] = (vni >> 16) as u8;
        f[5] = (vni >> 8) as u8;
        f[6] = vni as u8;
        f[7] = 0;
        // Non-zero inner bytes so a length/truncation bug cannot hide behind
        // an all-zero frame.
        for (i, b) in f[VXLAN_HEADER_LEN..].iter_mut().enumerate() {
            *b = i as u8;
        }
        f
    }

    #[test]
    fn valid_outer_accepts_vni_length_and_reserved_bits() {
        assert!(valid_outer(&outer(100, 14 + 60, 0x08, 0), 100, 1464));
        assert!(valid_outer(&outer(0xFFFFFF, 14, 0x08, 0), 0xFFFFFF, 1464));
        // Under the normal 1500 budget, the raw Ethernet cap is 1464.
        assert!(valid_outer(&outer(7, 1464, 0x08, 0), 7, 1464));
    }

    #[test]
    fn valid_outer_rejects_bad_vni_flags_reserved_or_length() {
        assert!(!valid_outer(&outer(101, 14 + 60, 0x08, 0), 100, 1464));
        assert!(!valid_outer(&outer(100, 14 + 60, 0x00, 0), 100, 1464));
        assert!(!valid_outer(&outer(100, 14 + 60, 0x08, 1), 100, 1464));
        assert!(!valid_outer(&outer(100, 1465, 0x08, 0), 100, 1464));
        assert!(!valid_outer(&outer(100, 13, 0x08, 0), 100, 1464));
        assert!(!valid_outer(&outer(100, 14 + 60, 0x08, 0), 100, 20));
        // The fourth VXLAN octet is reserved, not part of the VNI.
        let mut f = outer(100, 14 + 60, 0x08, 0);
        f[7] = 1;
        assert!(!valid_outer(&f, 100, 1464));
    }

    #[test]
    fn shared_vxlan_codec_output_is_valid_outer() {
        // The connector consumes the outer frames from the shared adapter
        // codec; prove that codec output satisfies this receiver's boundary
        // checks and round-trips through the shared parser.
        let mut inner = Vec::new();
        inner.extend_from_slice(&[0x02, 0, 0, 0, 0, 1, 0x02, 0, 0, 0, 0, 2, 0x08, 0x00]);
        inner.extend_from_slice(&[
            0x45, 0x00, 0x00, 0x1c, 0, 0, 0, 0, 64, 6, 0, 0, 10, 0, 0, 1, 10, 0, 0, 2,
        ]);
        assert_eq!(inner.len(), 14 + 20);
        let outer_frame =
            crate::vxlan::encapsulate_eth_vxlan(100, &inner).expect("shared encapsulate");
        assert!(valid_outer(&outer_frame, 100, 1464));
        let parsed = crate::vxlan::parse_eth_vxlan(&outer_frame, 100).expect("shared parse");
        assert_eq!(parsed.frame, &inner[..]);
    }
}
