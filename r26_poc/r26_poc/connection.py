"""Connection/stream core for the isolated R26 P4 credit PoC (TCP link)."""

import asyncio
import collections
import json
import os
import time

from . import protocol as P


class FrameTooLarge(Exception):
    pass


class TCPLink:
    def __init__(self, reader, writer, max_frame):
        self.reader = reader
        self.writer = writer
        self.max_frame = max_frame

    async def send_message(self, mtype, payload):
        if len(payload) + 1 > self.max_frame:
            raise FrameTooLarge(len(payload) + 1)
        self.writer.write(P.encode_message(mtype, payload))
        await self.writer.drain()

    async def recv_message(self):
        header = await self.reader.readexactly(5)
        length = int.from_bytes(header[:4], "big")
        if length + 1 > self.max_frame:
            raise FrameTooLarge(length + 1)
        payload = await self.reader.readexactly(length)
        return header[4], payload

    async def aclose(self):
        try:
            self.writer.close()
            await self.writer.wait_closed()
        except Exception:
            pass

    def abort_linger(self):
        """Force an RST (SO_LINGER 0) to simulate abrupt client failure."""
        try:
            import socket as _socket
            import struct as _struct
            sock = self.writer.get_extra_info("socket")
            if sock is not None:
                sock.setsockopt(_socket.SOL_SOCKET, _socket.SO_LINGER,
                                _struct.pack("ii", 1, 0))
        except Exception:
            pass
        try:
            self.writer.close()
        except Exception:
            pass


class Metrics:
    def __init__(self, path):
        self.path = path
        self.start = time.time()
        self.peak_recv_q = 0
        self.peak_hold = 0
        self.peak_sent = 0
        self.peak_released = 0
        self.peak_credit = 0
        self.peak_rss_kb = 0
        self.peak_pss_kb = 0
        self.samples = 0
        self._stop = asyncio.Event()

    async def sampler(self):
        while not self._stop.is_set():
            try:
                with open("/proc/self/status") as f:
                    for line in f:
                        if line.startswith("VmHWM:"):
                            self.peak_rss_kb = max(self.peak_rss_kb, int(line.split()[1]))
                try:
                    with open("/proc/self/smaps_rollup") as f:
                        for line in f:
                            if line.startswith("Pss:"):
                                self.peak_pss_kb = max(self.peak_pss_kb, int(line.split()[1]))
                except OSError:
                    pass
            except Exception:
                pass
            self.samples += 1
            await asyncio.sleep(0.1)

    def update(self, conn):
        buffered = conn.recv_q.qsize() + len(getattr(conn, "overflow", ()))
        self.peak_recv_q = max(self.peak_recv_q, buffered)
        self.peak_hold = max(self.peak_hold, getattr(conn, "overflow_bytes", 0))
        self.peak_sent = max(self.peak_sent, conn.sent_total)
        self.peak_released = max(self.peak_released, conn.released_total)
        self.peak_credit = max(self.peak_credit, conn.send_credit)

    async def write(self):
        self._stop.set()
        out = {
            "pid": os.getpid(),
            "uptime_s": round(time.time() - self.start, 3),
            "samples": self.samples,
            "peak_recv_q_plus_hold": self.peak_recv_q,
            "peak_hold": self.peak_hold,
            "peak_sent_bytes": self.peak_sent,
            "peak_released_bytes": self.peak_released,
            "peak_send_credit": self.peak_credit,
            "peak_rss_kb": self.peak_rss_kb,
            "peak_pss_kb": self.peak_pss_kb,
        }
        tmp = self.path + ".tmp"
        with open(tmp, "w") as f:
            json.dump(out, f)
        os.replace(tmp, self.path)


class Connection:
    """One stream per connection, credit-based or fire-and-forget (nofire).

    The link must already be established. Settings are supplied by the caller
    after the SETTINGS exchange (or directly in the PoC harness).
    """

    def __init__(self, link, is_client, settings, mode, metrics, on_log=None):
        self.link = link
        self.is_client = is_client
        self.settings = settings
        self.mode = mode
        self.metrics = metrics
        self.blocked_credit_waiters = 0
        self.blocked_read_waiters = 0
        self.blocked_write_waiters = 0
        self.on_log = on_log or (lambda msg: None)

        self.out_dir = P.DIR_C2S if is_client else P.DIR_S2C
        self.in_dir = P.DIR_S2C if is_client else P.DIR_C2S
        self.out_window = settings["init_c2s"] if is_client else settings["init_s2c"]
        self.in_window = settings["init_s2c"] if is_client else settings["init_c2s"]
        self.max_window = settings["max_window"]
        self.max_frame = settings["max_frame"]
        self.queue_elements = settings["queue_elements"]
        self.stream_id = 1

        self.sent_total = 0
        self.received_total = 0
        self.released_total = 0  # peer cumulative credits for our outbound direction
        self.send_credit = self.out_window
        self.local_released = 0  # bytes we released for the inbound direction
        self.fin_out = False
        self.fin_in = False
        self.both_fin = asyncio.Event()
        self.done = asyncio.Event()
        self.reset_reason = None
        self.closed = asyncio.Event()
        self.credit_cv = asyncio.Condition()
        self._close_futures = []

        self.recv_q = asyncio.Queue(
            maxsize=self.queue_elements
            if mode in ("credit", "credit_bounded", "nofire_bounded")
            else 0
        )
        # Inbound DATA is buffered in recv_q plus an overflow deque that can
        # hold the full inbound window. The reader never overwrites/drops DATA;
        # a frame beyond the authorized inbound window is a credit violation.
        self.overflow = collections.deque()
        self.overflow_bytes = 0
        self.out_data = asyncio.Queue()  # ordered DATA/FIN for our outbound direction
        self.out_ctrl = asyncio.Queue()  # CREDIT control (priority)
        self._writer_task = None
        self._reader_task = None
        self._drain_task = None
        self._write_lock = asyncio.Lock()
        self._out_event = asyncio.Event()
        self._in_event = asyncio.Event()  # wake read() on DATA/FIN/close (no polling sleep)

    # ---- lifecycle ----
    async def start(self):
        self._writer_task = asyncio.create_task(self._writer_loop())
        self._reader_task = asyncio.create_task(self._reader_loop())
        self.metrics.sampler_task = asyncio.create_task(self.metrics.sampler())

    async def wait_closed(self):
        await self.done.wait()

    async def wait_reader_done(self):
        if self._reader_task is not None:
            await self._reader_task

    def _log(self, msg):
        self.on_log(msg)

    def _abort(self, reason, message=""):
        if self.closed.is_set():
            return
        self.reset_reason = reason
        self._in_event.set()
        self._log(f"abort reason={reason} msg={message!r}")
        self.closed.set()
        self.done.set()
        for fut in list(self._close_futures):
            if not fut.done():
                fut.set_exception(RuntimeError(f"connection reset: {reason}"))
        # Wake credit waiters.
        asyncio.create_task(self._notify_credit_waiters())
        # Close the link (best effort).
        asyncio.create_task(self.link.aclose())

    async def _notify_credit_waiters(self):
        async with self.credit_cv:
            self.credit_cv.notify_all()

    async def close(self):
        self._abort("local_close")

    # ---- sender side ----
    @property
    def outstanding(self):
        return self.sent_total - self.released_total

    def _recompute_credit(self):
        outstanding = self.sent_total - self.released_total
        if outstanding < 0 or outstanding > self.out_window:
            # Inconsistent peer accounting; caller handles via validation.
            return None
        return max(0, min(self.out_window, self.out_window - outstanding))

    async def _wait_credit(self, nbytes):
        while True:
            credit = self._recompute_credit()
            if credit is None:
                self._abort("invalid_credit", "outstanding exceeded window")
                raise RuntimeError("invalid credit state")
            if credit >= nbytes:
                return credit
            self.blocked_credit_waiters += 1
            try:
                async with self.credit_cv:
                    while self._recompute_credit() is not None and self._recompute_credit() < nbytes:
                        if self.closed.is_set():
                            raise RuntimeError("connection closed while waiting for credit")
                        await self.credit_cv.wait()
            finally:
                self.blocked_credit_waiters -= 1

    async def send(self, data):
        if self.fin_out:
            raise RuntimeError("send after FIN")
        if self.mode in ("credit", "credit_bounded"):
            await self._wait_credit(len(data))
        # Commit the send only when the credit is available; in nofire mode
        # there is no credit gate (this is the architectural gap being modeled).
        self.sent_total += len(data)
        await self.out_data.put((P.T_DATA, P.pack_data(self.stream_id, data)))
        self._out_event.set()
        if os.environ.get("R26_POC_DEBUG"):
            self._log(f"queued DATA len={len(data)} out_data_qsize={self.out_data.qsize()}")

    async def eof(self):
        if self.fin_out:
            return
        self.fin_out = True
        self._log("FIN outbound")
        await self.out_data.put((P.T_FIN, P.pack_fin(self.stream_id, self.out_dir)))
        self._out_event.set()
        if self.fin_in:
            self.both_fin.set()
            self.done.set()

    async def reset(self, reason="client_reset"):
        """Send a RESET frame, then abort locally (R29 P4 lifecycle test)."""
        if self.closed.is_set():
            return
        try:
            await self.link.send_message(
                P.T_RESET, P.pack_reset(self.stream_id, 1, reason.encode("utf-8", "replace"))
            )
        except Exception:
            pass
        self._abort("local_reset", reason)

    # ---- receiver side ----
    def _handle_control(self, mtype, payload):
        self._log(f"ctrl type={mtype}")
        try:
            if mtype == P.T_CREDIT:
                stream, direction, cumulative, nonce = P.unpack_credit(payload)
                if stream != self.stream_id:
                    self._abort("unknown_stream", f"stream {stream}")
                    return
                if direction != self.out_dir:
                    # A credit for the wrong direction cannot be applied here.
                    self._abort("invalid_credit", f"direction {direction}")
                    return
                if cumulative < self.released_total:
                    # Duplicate/stale; do not double count.
                    self._log(f"stale credit cumulative={cumulative} last={self.released_total}")
                    return
                if cumulative > self.sent_total:
                    # Peer released more than it could have received in this direction.
                    self._abort("invalid_credit", "cumulative > sent")
                    return
                self.released_total = cumulative
                credit = self._recompute_credit()
                if credit is None:
                    self._abort("invalid_credit", "outstanding exceeded window")
                    return
                self._log(f"credit cum={cumulative} outstanding={self.sent_total - cumulative} credit={credit}")
                asyncio.create_task(self._notify_credit_waiters())
            elif mtype == P.T_FIN:
                stream, direction = P.unpack_fin(payload)
                if stream != self.stream_id:
                    self._abort("unknown_stream", f"stream {stream}")
                    return
                if direction != self.in_dir:
                    # FIN in the peer's outbound direction == our inbound direction.
                    # A FIN in our outbound direction is not something the peer can send.
                    self._abort("invalid_fin", f"direction {direction}")
                    return
                if self.fin_in:
                    self._log("duplicate FIN ignored")
                    return
                self.fin_in = True
                self._log("FIN inbound")
                if self.fin_out:
                    self.both_fin.set()
                    self.done.set()
            elif mtype == P.T_RESET:
                stream, reason, msg = P.unpack_reset(payload)
                if stream != self.stream_id:
                    self._abort("unknown_stream", f"stream {stream}")
                    return
                self._abort("reset", msg.decode("utf-8", "replace"))
            elif mtype == P.T_SETTINGS:
                self._log("unexpected SETTINGS after handshake")
                self._abort("protocol_error", "late settings")
            else:
                self._abort("protocol_error", f"unknown type {mtype}")
        except Exception as e:
            self._abort("protocol_error", str(e))

    def _buffered_bytes(self):
        return self.received_total - self.local_released

    def _offer_data(self, data, prior_outstanding):
        """Admit DATA without dropping. Abort only on a true window exceed."""
        if self.mode == "nofire":
            # Unbounded buffer: the R26 no-flow-control model.
            self.recv_q.put_nowait(data)
            return True
        # prior_outstanding is received-before-this-frame minus released.
        if prior_outstanding + len(data) > self.in_window:
            self._abort("credit_violation",
                        "DATA beyond authorized inbound window")
            return False
        if self.recv_q.qsize() < self.recv_q.maxsize:
            self.recv_q.put_nowait(data)
            return True
        # recv_q is count-bounded; overflow holds the rest up to the window.
        self.overflow.append(data)
        self.overflow_bytes += len(data)
        return True

    async def read(self):
        if os.environ.get("R26_POC_DEBUG"):
            self._log(f"read call task={asyncio.current_task().get_name()} q={self.recv_q.qsize()} ovf={len(self.overflow)} recv={self.received_total} rel={self.local_released} fin_in={self.fin_in}")
        while not self.closed.is_set():
            data = None
            if not self.recv_q.empty():
                data = await self.recv_q.get()
            elif self.overflow:
                data = self.overflow.popleft()
                self.overflow_bytes -= len(data)
            else:
                # Only EOF when no DATA remains in either buffer (FIN may
                # arrive before the app has drained buffered DATA).
                if self.fin_in:
                    if os.environ.get("R26_POC_DEBUG"):
                        self._log(f"read EOF fin_in=True qsize={self.recv_q.qsize()} ovf={len(self.overflow)} received={self.received_total} released={self.local_released}")
                    if os.environ.get("R26_POC_DEBUG"):
                        self._log("read returning None (EOF)")
                    return None
                self._in_event.clear()
                # Re-check after clearing to avoid a lost wakeup.
                if not self.recv_q.empty() or self.overflow:
                    continue
                if self.fin_in:
                    if os.environ.get("R26_POC_DEBUG"):
                        self._log(f"read EOF fin_in=True qsize={self.recv_q.qsize()} ovf={len(self.overflow)} received={self.received_total} released={self.local_released}")
                    if os.environ.get("R26_POC_DEBUG"):
                        self._log("read returning None (EOF)")
                    return None
                self.blocked_read_waiters += 1
                try:
                    await self._in_event.wait()
                finally:
                    self.blocked_read_waiters -= 1
                continue
            # Release capacity: grant cumulative credits for the inbound direction.
            self.local_released += len(data)
            cumulative = self.local_released
            if cumulative > self.received_total:
                self._abort("invalid_credit", "local released > received")
                return None
            try:
                await self.out_ctrl.put(
                    (P.T_CREDIT, P.pack_credit(self.stream_id, self.in_dir, cumulative, 0))
                )
                self._out_event.set()
            except Exception:
                self._abort("queue_full", "credit queue full")
                return None
            self._log(f"send credit cum={cumulative} dir={self.in_dir}")
            if os.environ.get("R26_POC_DEBUG"):
                self._log(f"read returning data len={len(data)} released={self.local_released} task={asyncio.current_task().get_name()}")
            return data

    async def _reader_loop(self):
        self._log("reader start")
        try:
            while not self.closed.is_set():
                self._log("recv wait")
                mtype, payload = await self.link.recv_message()
                self._log(f"recv type={mtype} len={len(payload)}")
                if mtype == P.T_DATA:
                    stream, data = P.unpack_data(payload)
                    if stream != self.stream_id:
                        self._abort("unknown_stream", f"stream {stream}")
                        continue
                    prior_outstanding = self.received_total - self.local_released
                    self.received_total += len(data)
                    if not self._offer_data(data, prior_outstanding):
                        continue
                elif mtype in (P.T_CREDIT, P.T_FIN, P.T_RESET, P.T_SETTINGS):
                    self._handle_control(mtype, payload)
                # Wake a blocked reader for any inbound frame (DATA/control/FIN/
                # RESET) so read() needs no arbitrary polling sleep.
                self._in_event.set()
        except P.FrameTooLarge as e:
            self._abort("oversized_frame", str(e))
        except (asyncio.IncompleteReadError, ConnectionError, OSError) as e:
            self._abort("transport_eof", type(e).__name__)
        except Exception as e:
            self._abort("reader_error", str(e))

    async def _next_outbound(self):
        """Return the next outbound (type, payload), giving CONTROL priority.

        Never cancel a queued-getter that may already have dequeued an item
        (that loses DATA). Producers signal an event; this loop re-checks both
        queues without cancelling getters, preserving DATA/FIN order while
        giving CREDIT priority (R28 P1).
        """
        while True:
            try:
                return self.out_ctrl.get_nowait()
            except asyncio.QueueEmpty:
                pass
            try:
                return self.out_data.get_nowait()
            except asyncio.QueueEmpty:
                pass
            self._out_event.clear()
            # Re-check after clearing to avoid a lost wakeup.
            try:
                return self.out_ctrl.get_nowait()
            except asyncio.QueueEmpty:
                pass
            try:
                return self.out_data.get_nowait()
            except asyncio.QueueEmpty:
                pass
            await self._out_event.wait()

    async def _writer_loop(self):
        try:
            while not self.closed.is_set():
                mtype, payload = await self._next_outbound()
                self._log(f"writer send type={mtype} len={len(payload)}")
                self.blocked_write_waiters += 1
                try:
                    await self.link.send_message(mtype, payload)
                finally:
                    self.blocked_write_waiters -= 1
                if os.environ.get("R26_POC_DEBUG"):
                    self._log(f"writer sent type={mtype} len={len(payload)}")
        except (FrameTooLarge, ConnectionError, OSError) as e:
            self._abort("write_error", type(e).__name__)
        except Exception as e:
            self._abort("writer_error", str(e))

    async def aclose(self):
        try:
            self.writer.close()
            await self.writer.wait_closed()
        except Exception:
            pass
