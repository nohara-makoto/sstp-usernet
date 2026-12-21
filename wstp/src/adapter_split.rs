//! R37b P1 — experimental adapter: `SplitWriter` for AsyncWrite.
//!
//! Wraps any `AsyncWrite` and performs standard *partial writes*: a write
//! larger than `max` is truncated to `max` and reported as such, so the caller
//! (e.g. `write_all`) continues with the remainder. No custom framing/protocol,
//! no internal buffering of the remainder — the remainder stays with the caller
//! (standard AsyncWrite contract). The inner `PipeStream` writes atomically per
//! call (Ok(len) or Pending), so truncation is lossless and cancellation-safe.
//!
//! This is default-off and unused by the product paths; it is an isolated
//! experimental adapter (R37b approval). Chunk size = max (64KiB), i.e. the
//! minimal split (not over-splitting into tiny messages).

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::AsyncWrite;

pub struct SplitWriter<W> {
    inner: W,
    max: usize,
}

impl<W: AsyncWrite + Unpin> SplitWriter<W> {
    pub fn new(inner: W, max: usize) -> Self {
        debug_assert!(max > 0);
        Self { inner, max }
    }

    pub fn inner_mut(&mut self) -> &mut W {
        &mut self.inner
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for SplitWriter<W> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let n = buf.len().min(this.max);
        Pin::new(&mut this.inner).poll_write(cx, &buf[..n])
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        Pin::new(&mut this.inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        Pin::new(&mut this.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::PipeStream;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::time::Duration;

    fn payload(size: usize) -> Vec<u8> {
        (0..size).map(|i| (i % 251) as u8).collect()
    }

    async fn roundtrip(size: usize, cap: usize) {
        let (w, r) = PipeStream::pair(cap, 64 * 1024);
        let data = payload(size);
        let data_writer = data.clone();
        let writer = tokio::spawn(async move {
            let mut w = SplitWriter::new(w, 64 * 1024);
            w.write_all(&data_writer).await.unwrap();
            w.flush().await.unwrap();
        });
        let mut got = Vec::new();
        let mut r = r;
        r.read_to_end(&mut got).await.unwrap();
        writer.await.unwrap();
        assert_eq!(got, data, "size {size} cap {cap}");
    }

    #[tokio::test]
    async fn split_sizes_boundaries() {
        // <64KiB, ==64KiB, 64KiB+1, 128KiB, 1MiB
        for size in [1024usize, 65536, 65537, 131072, 1024 * 1024] {
            roundtrip(size, 16).await;
        }
    }

    #[tokio::test]
    async fn split_reports_partial_write_at_boundary() {
        // `poll_write` must return Ok(64KiB) for a 64KiB+1 buffer and then the
        // remainder, with no loss/duplication (standard AsyncWrite contract).
        let (w, r) = PipeStream::pair(64, 64 * 1024);
        let data = payload(64 * 1024 + 1);
        let data_reader = data.clone();
        let writer = tokio::spawn(async move {
            let mut w = SplitWriter::new(w, 64 * 1024);
            let first = w.write(&data_reader).await.unwrap();
            assert_eq!(first, 64 * 1024, "first partial write");
            let second = w.write(&data_reader[64 * 1024..]).await.unwrap();
            assert_eq!(second, 1, "remainder write");
            w.flush().await.unwrap();
        });
        let mut got = Vec::new();
        let mut r = r;
        r.read_to_end(&mut got).await.unwrap();
        writer.await.unwrap();
        assert_eq!(got, data, "boundary split preserved bytes");
    }

    #[tokio::test]
    async fn split_resumes_from_full_queue() {
        // Tiny capacity: the writer must Pending, then resume as the reader drains.
        let (w, r) = PipeStream::pair(4, 64 * 1024);
        let data = payload(2 * 1024 * 1024);
        let data_writer = data.clone();
        let writer = tokio::spawn(async move {
            let mut w = SplitWriter::new(w, 64 * 1024);
            w.write_all(&data_writer).await.unwrap();
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut got = Vec::new();
        let mut r = r;
        r.read_to_end(&mut got).await.unwrap();
        writer.await.unwrap();
        assert_eq!(got, data, "resume from full queue");
    }

    #[tokio::test]
    async fn split_cancel_pending_is_safe_prefix() {
        let (w, r) = PipeStream::pair(2, 64 * 1024);
        let data = payload(4 * 1024 * 1024);
        let data_writer = data.clone();
        let writer = tokio::spawn(async move {
            let mut w = SplitWriter::new(w, 64 * 1024);
            let _ = w.write_all(&data_writer).await;
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        writer.abort(); // cancel while Pending
        let mut got = Vec::new();
        let mut r = r;
        let _ = r.read_to_end(&mut got).await;
        assert!(got.len() <= data.len());
        // Delivered bytes must be a contiguous prefix (no duplication/reorder).
        assert_eq!(&data[..got.len()], &got[..], "caused prefix corruption");
    }
}
