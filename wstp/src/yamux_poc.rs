//! R35 — Yamux 0.14.1 direct-integration PoC (default-off, experimental).
//!
//! Scope (1:1): 1 Engine.IO session == 1 TLS connection == 1 Yamux connection
//! == 1 Yamux stream == 1 application TCP connection. The Yamux connection runs
//! over the existing post-CONNECT byte stream (no credit prelude/frames); a
//! single stream is bridged to the upstream (server) or the local SOCKS5/HTTP
//! CONNECT peer (client). The existing credit DATA/CREDIT path is not used here.
//!
//! Structure: a driver task owns the `yamux::Connection` and keeps polling it
//! (window updates, control, FIN) while a separate task bridges the single
//! stream to the peer. A stream read/write wait therefore cannot stop the
//! connection driver. No custom multiplexer, window update, or credit protocol:
//! all of that is the upstream yamux library. tokio <-> futures-io uses
//! tokio-util compat (`FuturesIo` / `TokioIo`).

#![forbid(unsafe_code)]

use std::io;
#[cfg(feature = "r39-layer-metrics")]
use std::pin::Pin;
#[cfg(feature = "r39-layer-metrics")]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(feature = "r39-layer-metrics")]
use std::sync::Arc;
#[cfg(feature = "r39-layer-metrics")]
use std::task::{Context, Poll};
#[cfg(feature = "r39-layer-metrics")]
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_util::compat::{FuturesAsyncReadCompatExt, TokioAsyncReadCompatExt};

use crate::relay::{relay_bidirectional, relay_bidirectional_half_close, RelayLimits};

/// Finite, deliberate connection budgets (no 512 streams / 1 GiB defaults).
fn yamux_config() -> yamux::Config {
    let mut cfg = yamux::Config::default();
    cfg.set_max_num_streams(2);
    // >= 256 KiB * max_num_streams (yamux invariant); total receive window is
    // bounded so a slow/large transfer cannot grow memory without limit.
    cfg.set_max_connection_receive_window(Some(4 * 1024 * 1024));
    cfg
}

/// Counting wrapper around the Yamux stream used only by the R39 P3 layer
/// trace.  It records stream read/write/EOF/flush/shutdown so the first layer
/// that diverges from the application TCP counters can be identified.  It is
/// diagnostic only and is compiled out unless `r39-layer-metrics` is enabled.
#[cfg(feature = "r39-layer-metrics")]
struct CountingStream<S> {
    inner: S,
    read: Arc<AtomicU64>,
    write: Arc<AtomicU64>,
    eof: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
}

#[cfg(feature = "r39-layer-metrics")]
impl<S: AsyncRead + Unpin> AsyncRead for CountingStream<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        match Pin::new(&mut this.inner).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                let n = buf.filled().len() - before;
                if n == 0 {
                    this.eof.store(true, Ordering::Relaxed);
                    crate::r39_metrics::stream_eof();
                } else {
                    this.read.fetch_add(n as u64, Ordering::Relaxed);
                    crate::r39_metrics::stream_read(n as u64);
                }
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(e)) => {
                crate::r39_metrics::stream_error(&format!("read:{e}"));
                Poll::Ready(Err(e))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

#[cfg(feature = "r39-layer-metrics")]
impl<S: AsyncWrite + Unpin> AsyncWrite for CountingStream<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_write(cx, buf) {
            Poll::Ready(Ok(n)) => {
                this.write.fetch_add(n as u64, Ordering::Relaxed);
                crate::r39_metrics::stream_write(n as u64);
                Poll::Ready(Ok(n))
            }
            Poll::Ready(Err(e)) => {
                crate::r39_metrics::stream_error(&format!("write:{e}"));
                Poll::Ready(Err(e))
            }
            Poll::Pending => Poll::Pending,
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_flush(cx) {
            Poll::Ready(Ok(())) => {
                crate::r39_metrics::stream_flush(true);
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(e)) => {
                crate::r39_metrics::stream_error(&format!("flush:{e}"));
                Poll::Ready(Err(e))
            }
            Poll::Pending => Poll::Pending,
        }
    }

    fn poll_shutdown(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_shutdown(cx) {
            Poll::Ready(Ok(())) => {
                this.shutdown.store(true, Ordering::Relaxed);
                crate::r39_metrics::stream_shutdown();
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(e)) => {
                crate::r39_metrics::stream_error(&format!("shutdown:{e}"));
                Poll::Ready(Err(e))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

/// Run one Yamux connection over `io` (the WSTP post-CONNECT byte stream) and
/// bridge the single stream to `peer` (upstream TCP on the server, local SOCKS5
/// / HTTP CONNECT socket on the client). `server` selects the yamux role.
/// Why the Yamux connection driver closed.  A clean peer EOF (`None` from
/// `poll_next_inbound`) is the only normal drain path; every error variant is
/// classified separately so a transport/protocol failure is never reported as
/// a successful drain or `driver_close_ok`.
#[derive(Debug)]
enum CloseReason {
    PeerClosed,
    Transport(String),
    Protocol(String),
    Closed,
    Cancelled,
}

impl CloseReason {
    fn event(&self) -> &'static str {
        match self {
            CloseReason::PeerClosed => "driver_close_ok",
            CloseReason::Transport(_) => "driver_close_transport_err",
            CloseReason::Protocol(_) => "driver_close_proto_err",
            CloseReason::Closed => "driver_close_closed",
            CloseReason::Cancelled => "driver_close_cancelled",
        }
    }
}

fn classify_close_error(e: &yamux::ConnectionError) -> CloseReason {
    match e {
        yamux::ConnectionError::Io(err) => CloseReason::Transport(err.to_string()),
        yamux::ConnectionError::Decode(err) => CloseReason::Protocol(err.to_string()),
        yamux::ConnectionError::NoMoreStreamIds
        | yamux::ConnectionError::TooManyStreams
        | yamux::ConnectionError::InvalidWindowUpdate => CloseReason::Protocol(e.to_string()),
        yamux::ConnectionError::Closed => CloseReason::Closed,
        &_ => CloseReason::Protocol(e.to_string()),
    }
}

#[cfg(test)]
mod close_reason_tests {
    use super::{classify_close_error, run_session, RelayLimits, CloseReason};
    use tokio_util::sync::CancellationToken;
    use yamux::ConnectionError;

    #[test]
    fn classify_close_error_is_never_clean() {
        let io = yamux::ConnectionError::Io(std::io::Error::new(
            std::io::ErrorKind::Other,
            "boom",
        ));
        assert!(matches!(
            classify_close_error(&io),
            CloseReason::Transport(_)
        ));
        assert!(matches!(
            classify_close_error(&yamux::ConnectionError::Closed),
            CloseReason::Closed
        ));
    }

    #[tokio::test]
    async fn run_session_cancelled_token_returns_quickly() {
        let (a, b) = tokio::io::duplex(64);
        let token = CancellationToken::new();
        token.cancel();
        let res = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            run_session(a, b, true, RelayLimits::disabled(), token),
        )
        .await;
        assert!(res.is_ok(), "run_session did not return: {res:?}");
        assert!(res.unwrap().is_err());
    }
}

pub async fn run_session<Io, Peer>(
    io: Io,
    peer: Peer,
    server: bool,
    limits: RelayLimits,
    token: tokio_util::sync::CancellationToken,
) -> io::Result<()>
where
    Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    Peer: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let driver_io = <Io as TokioAsyncReadCompatExt>::compat(io);
    let (stream_tx, stream_rx) = tokio::sync::oneshot::channel::<yamux::Stream>();
    let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
    #[cfg(feature = "r39-layer-metrics")]
    let conn = {
        static YCONN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        YCONN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    };
    #[cfg(feature = "r39-layer-metrics")]
    crate::r39_metrics::driver_event("session_start", 0);
    let token_driver = token.clone();

    // The driver and the relay are joined, not spawned separately: dropping
    // this future (parent task cancellation/abort) drops both, and there is no
    // detached driver task that can outlive the session.  The token is the
    // session cancellation point; normal completion uses stop_rx/relay EOF.
    let driver_future = async move {
        #[cfg(feature = "r39-layer-metrics")]
        crate::r39_metrics::driver_event("driver_start", 0);
        let mut yamux_conn = yamux::Connection::new(
            driver_io,
            yamux_config(),
            if server {
                yamux::Mode::Server
            } else {
                yamux::Mode::Client
            },
        );
        let first = tokio::select! {
            _ = token_driver.cancelled() => None,
            first = async {
                if server {
                    std::future::poll_fn(|cx| yamux_conn.poll_next_inbound(cx)).await
                } else {
                    Some(std::future::poll_fn(|cx| yamux_conn.poll_new_outbound(cx)).await)
                }
            } => first,
        };
        match first {
            Some(Ok(stream)) => {
                if stream_tx.send(stream).is_err() {
                    return;
                }
            }
            _ => return,
        }
        // Keep the connection driver alive while the bridge runs, so window
        // updates / control / FIN continue even when the stream waits.
        //
        // On the server, a clean relay end is not a peer close: the peer may
        // still hold unread data in the Yamux window.  Wait for the peer's
        // inbound EOF (None) or a transport/protocol error instead of using a
        // fixed idle deadline: a healthy but slow peer must not be
        // force-closed, and the close reason is classified below.  On the
        // client, the relay ending after its read side drained is a clean
        // client-side end and the connection is closed.  Token cancellation
        // is abnormal and never reported as a clean drain.
        let reason = 'outer: loop {
            tokio::select! {
                _ = token_driver.cancelled() => break CloseReason::Cancelled,
                _ = &mut stop_rx => {
                    let r = if server {
                        let wait_start = std::time::Instant::now();
                        let r = loop {
                            match std::future::poll_fn(|cx| yamux_conn.poll_next_inbound(cx)).await {
                                Some(Ok(_)) => continue,
                                None => break CloseReason::PeerClosed,
                                Some(Err(e)) => break classify_close_error(&e),
                            }
                        };
                        #[cfg(feature = "r39-layer-metrics")]
                        crate::r39_metrics::driver_event_note(
                            "peer_close_end",
                            0,
                            &format!(
                                "elapsed_ms={} reason={:?}",
                                wait_start.elapsed().as_millis(),
                                r
                            ),
                        );
                        r
                    } else {
                        CloseReason::PeerClosed
                    };
                    break 'outer r;
                }
                s = std::future::poll_fn(|cx| yamux_conn.poll_next_inbound(cx)) => match s {
                    Some(Ok(_)) => {}
                    None => break 'outer CloseReason::PeerClosed,
                    Some(Err(e)) => break 'outer classify_close_error(&e),
                },
            }
        };
        let close = std::future::poll_fn(|cx| yamux_conn.poll_close(cx));
        let close_res = tokio::time::timeout(std::time::Duration::from_secs(2), close).await;
        #[cfg(feature = "r39-layer-metrics")]
        {
            let (event, note) = match (&reason, &close_res) {
                (CloseReason::PeerClosed, Ok(Ok(())))
                | (CloseReason::PeerClosed, Ok(Err(yamux::ConnectionError::Closed))) => {
                    ("driver_close_ok", None)
                }
                (CloseReason::PeerClosed, Ok(Err(e))) => {
                    ("driver_close_err", Some(format!("close: {e}")))
                }
                (CloseReason::PeerClosed, Err(_)) => ("driver_close_timeout", None),
                (r, Ok(Ok(()))) => (r.event(), Some("closed".to_string())),
                (r, Ok(Err(e))) => (r.event(), Some(format!("close: {e}"))),
                (r, Err(_)) => (r.event(), Some("close timeout".to_string())),
            };
            crate::r39_metrics::driver_event(event, 0);
            if let Some(note) = note {
                crate::r39_metrics::driver_event_note(event, 0, &note);
            }
        }
    };

    let relay_future = async move {
        let res = tokio::select! {
            _ = token.cancelled() => Err(io::Error::other("session cancelled")),
            r = async {
                let stream = match stream_rx.await {
                    Ok(s) => s,
                    Err(_) => return Err(io::Error::other("yamux driver failed before stream")),
                };
                let yamux_io = <yamux::Stream as FuturesAsyncReadCompatExt>::compat(stream);
                #[cfg(feature = "r39-layer-metrics")]
                let yamux_io = CountingStream {
                    inner: yamux_io,
                    read: Arc::new(AtomicU64::new(0)),
                    write: Arc::new(AtomicU64::new(0)),
                    eof: Arc::new(AtomicBool::new(false)),
                    shutdown: Arc::new(AtomicBool::new(false)),
                };
                #[cfg(feature = "r39-layer-metrics")]
                let metrics_conn = conn;
                #[cfg(not(feature = "r39-layer-metrics"))]
                let metrics_conn = 0u64;
                let res = if server {
                    relay_bidirectional(yamux_io, peer, limits, metrics_conn).await
                } else {
                    relay_bidirectional_half_close(yamux_io, peer, limits, metrics_conn).await
                };
                let _ = stop_tx.send(());
                #[cfg(feature = "r39-layer-metrics")]
                crate::r39_metrics::driver_event("stop_tx_sent", 0);
                res
            } => r,
        };
        #[cfg(feature = "r39-layer-metrics")]
        {
            let note = match &res {
                Ok(()) => "ok".to_string(),
                Err(e) => format!("err:{e}"),
            };
            crate::r39_metrics::driver_event_note("relay_end", 0, &note);
        }
        res
    };

    #[cfg(feature = "r39-layer-metrics")]
    let (drv_res, relay_res) = tokio::join!(
        crate::r39_metrics::CONN.scope(conn, driver_future),
        crate::r39_metrics::CONN.scope(conn, relay_future),
    );
    #[cfg(not(feature = "r39-layer-metrics"))]
    let (drv_res, relay_res) = tokio::join!(driver_future, relay_future);
    let _ = drv_res;
    #[cfg(feature = "r39-layer-metrics")]
    crate::r39_metrics::driver_event("driver_done", 0);
    relay_res
}
