//! Ordered byte-stream adapter over a message transport.
//!
//! Engine.IO is message-oriented; rustls needs a reliable ordered byte
//! stream. `PipeStream` adapts an mpsc channel of binary messages to
//! `AsyncRead`/`AsyncWrite`:
//! - message boundaries are not preserved on read (coalescing allowed),
//!   and write chunks become messages (splitting allowed) - TLS record
//!   boundaries are never tied to message boundaries;
//! - the channel is bounded: `poll_write` applies backpressure by
//!   returning `Pending` when full, never silently dropping bytes;
//! - a write larger than `max_message` is a hard error (fail-closed);
//! - channel close = EOF on read / BrokenPipe on write. Transport errors
//!   surface as io errors, never as a successful empty stream.

use std::collections::VecDeque;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::mpsc;

pub const DEFAULT_QUEUE_CAPACITY: usize = 64;
pub const DEFAULT_MAX_MESSAGE: usize = 64 * 1024;

type PermitFuture = std::pin::Pin<
    Box<
        dyn std::future::Future<
                Output = Result<mpsc::OwnedPermit<Bytes>, mpsc::error::SendError<()>>,
            > + Send,
    >,
>;

pub struct PipeStream {
    rx: mpsc::Receiver<Bytes>,
    tx: std::sync::Arc<mpsc::Sender<Bytes>>,
    pending_permit: Option<PermitFuture>,
    pending_read: VecDeque<u8>,
    max_message: usize,
    write_closed: bool,
}

impl PipeStream {
    pub fn new(rx: mpsc::Receiver<Bytes>, tx: mpsc::Sender<Bytes>, max_message: usize) -> Self {
        Self {
            rx,
            tx: std::sync::Arc::new(tx),
            pending_permit: None,
            pending_read: VecDeque::new(),
            max_message,
            write_closed: false,
        }
    }

    /// Create a connected in-memory pair (each direction bounded).
    pub fn pair(capacity: usize, max_message: usize) -> (PipeStream, PipeStream) {
        let (a_tx, b_rx) = mpsc::channel(capacity);
        let (b_tx, a_rx) = mpsc::channel(capacity);
        (
            PipeStream::new(a_rx, a_tx, max_message),
            PipeStream::new(b_rx, b_tx, max_message),
        )
    }

    pub fn sender(&self) -> std::sync::Arc<mpsc::Sender<Bytes>> {
        self.tx.clone()
    }
}

impl AsyncRead for PipeStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if !self.pending_read.is_empty() {
            let n = self.pending_read.len().min(buf.remaining());
            if n == 0 {
                return Poll::Ready(Ok(()));
            }
            let chunk: Vec<u8> = self.pending_read.drain(..n).collect();
            buf.put_slice(&chunk);
            return Poll::Ready(Ok(()));
        }
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(msg)) => {
                if msg.len() > self.max_message {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "message exceeds max_message",
                    )));
                }
                let n = msg.len().min(buf.remaining());
                buf.put_slice(&msg[..n]);
                if n < msg.len() {
                    self.pending_read.extend(&msg[n..]);
                }
                Poll::Ready(Ok(()))
            }
            Poll::Ready(None) => Poll::Ready(Ok(())), // EOF
            Poll::Pending => Poll::Pending,
        }
    }
}

impl AsyncWrite for PipeStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.write_closed {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "write after shutdown",
            )));
        }
        if buf.len() > self.max_message {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "write exceeds max_message",
            )));
        }
        // Fast path, then bounded reserve with proper waker registration.
        if self.pending_permit.is_none() {
            match self.tx.try_send(Bytes::copy_from_slice(buf)) {
                Ok(()) => return Poll::Ready(Ok(buf.len())),
                Err(mpsc::error::TrySendError::Full(_)) => {
                    self.pending_permit = Some(Box::pin((*self.tx).clone().reserve_owned()));
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "message channel closed",
                    )));
                }
            }
        }
        let mut fut = self.pending_permit.take().expect("permit future present");
        match fut.as_mut().poll(cx) {
            Poll::Ready(Ok(permit)) => {
                permit.send(Bytes::copy_from_slice(buf));
                Poll::Ready(Ok(buf.len()))
            }
            Poll::Ready(Err(_)) => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "message channel closed",
            ))),
            Poll::Pending => {
                self.pending_permit = Some(fut);
                Poll::Pending
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.write_closed = true;
        Poll::Ready(Ok(()))
    }
}
