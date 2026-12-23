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
pub async fn run_session<Io, Peer>(
    io: Io,
    peer: Peer,
    server: bool,
    limits: RelayLimits,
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
        let first: Option<Result<yamux::Stream, yamux::ConnectionError>> = if server {
            std::future::poll_fn(|cx| yamux_conn.poll_next_inbound(cx)).await
        } else {
            match std::future::poll_fn(|cx| yamux_conn.poll_new_outbound(cx)).await {
                Ok(s) => Some(Ok(s)),
                Err(e) => Some(Err(e)),
            }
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
        loop {
            tokio::select! {
                _ = &mut stop_rx => {
                    if server {
                        // Clean relay end: keep the connection open and wait
                        // for the peer to close after it has drained. Closing
                        // here (poll_close) can discard stream data the peer
                        // has not read yet; driver_close_ok only proves
                        // poll_close returned within the bound, not that the
                        // lower transport delivered the tail. The normal path
                        // is inbound None (peer close); the deadline is only
                        // forced recovery for an abnormal peer that never
                        // closes, and is logged as such.
                        let cleanup = std::time::Duration::from_secs(10);
                        let deadline = std::time::Instant::now() + cleanup;
                        let mut forced = false;
                        loop {
                            let remaining =
                                deadline.saturating_duration_since(std::time::Instant::now());
                            if remaining.is_zero() {
                                forced = true;
                                break;
                            }
                            let waited = tokio::time::timeout(remaining, async {
                                match std::future::poll_fn(|cx| yamux_conn.poll_next_inbound(cx)).await {
                                    Some(Ok(_)) => Ok(()), // extra stream; keep waiting
                                    Some(Err(_)) | None => Err(()),
                                }
                            })
                            .await;
                            match waited {
                                Ok(Err(())) => break, // peer closed: clean drain
                                Ok(Ok(())) => continue,
                                Err(_) => {
                                    forced = true;
                                    break;
                                }
                            }
                        }
                        let close = std::future::poll_fn(|cx| yamux_conn.poll_close(cx));
                        match tokio::time::timeout(std::time::Duration::from_secs(2), close).await {
                            Ok(Ok(())) => {
                                #[cfg(feature = "r39-layer-metrics")]
                                crate::r39_metrics::driver_event(
                                    if forced {
                                        "driver_close_forced"
                                    } else {
                                        "driver_close_ok"
                                    },
                                    0,
                                );
                            }
                            Ok(Err(e)) => {
                                #[cfg(feature = "r39-layer-metrics")]
                                crate::r39_metrics::driver_event_note(
                                    "driver_close_err", 0, &e.to_string(),
                                );
                            }
                            Err(_) => {
                                #[cfg(feature = "r39-layer-metrics")]
                                crate::r39_metrics::driver_event_note(
                                    "driver_close_timeout", 0, "",
                                );
                            }
                        }
                        break;
                    }
                    // Client side: the relay ended after its read side
                    // drained (the peer FIN was received), so a bounded close
                    // is safe and wakes the peer/cleanup path.
                    let close = std::future::poll_fn(|cx| yamux_conn.poll_close(cx));
                    match tokio::time::timeout(std::time::Duration::from_secs(2), close).await {
                        Ok(Ok(())) => {
                            #[cfg(feature = "r39-layer-metrics")]
                            crate::r39_metrics::driver_event("driver_close_ok", 0);
                        }
                        Ok(Err(e)) => {
                            #[cfg(feature = "r39-layer-metrics")]
                            crate::r39_metrics::driver_event_note(
                                "driver_close_err", 0, &e.to_string(),
                            );
                        }
                        Err(_) => {
                            #[cfg(feature = "r39-layer-metrics")]
                            crate::r39_metrics::driver_event_note(
                                "driver_close_timeout", 0, "",
                            );
                        }
                    }
                    break;
                }
                s = std::future::poll_fn(|cx| yamux_conn.poll_next_inbound(cx)) => match s {
                    Some(Ok(_)) => { /* extra stream: not used in 1:1 PoC */ }
                    Some(Err(_)) | None => break,
                },
            }
        }
    };
    #[cfg(feature = "r39-layer-metrics")]
    let driver = tokio::spawn(crate::r39_metrics::CONN.scope(conn, driver_future));
    #[cfg(not(feature = "r39-layer-metrics"))]
    let driver = tokio::spawn(driver_future);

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
    let relay_future = async {
        if server {
            relay_bidirectional(yamux_io, peer, limits, metrics_conn).await
        } else {
            relay_bidirectional_half_close(yamux_io, peer, limits, metrics_conn).await
        }
    };
    #[cfg(feature = "r39-layer-metrics")]
    let res = crate::r39_metrics::CONN.scope(conn, relay_future).await;
    #[cfg(not(feature = "r39-layer-metrics"))]
    let res = relay_future.await;
    #[cfg(feature = "r39-layer-metrics")]
    {
        let note = match &res {
            Ok(()) => "ok".to_string(),
            Err(e) => format!("err:{e}"),
        };
        crate::r39_metrics::driver_event_note("relay_end", 0, &note);
    }
    let _ = stop_tx.send(());
    #[cfg(feature = "r39-layer-metrics")]
    crate::r39_metrics::driver_event("stop_tx_sent", 0);
    let _ = driver.await;
    #[cfg(feature = "r39-layer-metrics")]
    crate::r39_metrics::driver_event("driver_done", 0);
    res
}
