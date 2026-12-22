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
    // Flush/close window before the driver stops: a completed relay must not
    // drop the Connection with buffered outbound frames/FIN still unpublished.
    let close_drain = limits.close_drain();

    let driver = tokio::spawn(async move {
        let mut conn = yamux::Connection::new(
            driver_io,
            yamux_config(),
            if server {
                yamux::Mode::Server
            } else {
                yamux::Mode::Client
            },
        );
        let first: Option<Result<yamux::Stream, yamux::ConnectionError>> = if server {
            std::future::poll_fn(|cx| conn.poll_next_inbound(cx)).await
        } else {
            match std::future::poll_fn(|cx| conn.poll_new_outbound(cx)).await {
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
                    // Graceful close/flush before dropping the Connection.
                    // poll_close flushes buffered outbound frames and the
                    // stream FIN; the bound prevents an unbounded close wait.
                    let _ = tokio::time::timeout(
                        close_drain,
                        std::future::poll_fn(|cx| conn.poll_close(cx)),
                    )
                    .await;
                    break;
                }
                s = std::future::poll_fn(|cx| conn.poll_next_inbound(cx)) => match s {
                    Some(Ok(_)) => { /* extra stream: not used in 1:1 PoC */ }
                    Some(Err(_)) | None => break,
                },
            }
        }
    });

    let stream = match stream_rx.await {
        Ok(s) => s,
        Err(_) => return Err(io::Error::other("yamux driver failed before stream")),
    };
    let yamux_io = <yamux::Stream as FuturesAsyncReadCompatExt>::compat(stream);
    let res = if server {
        relay_bidirectional(yamux_io, peer, limits).await
    } else {
        relay_bidirectional_half_close(yamux_io, peer, limits).await
    };
    let _ = stop_tx.send(());
    let _ = driver.await;
    res
}
