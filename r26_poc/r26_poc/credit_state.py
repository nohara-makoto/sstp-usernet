"""Minimal deterministic credit state machine (R28 P2).

Isolated from transport/TLS/echo/network timing. Per direction:
- window: initial/authorized byte capacity (and max frame/count budgets).
- sent: cumulative DATA submitted by the sender.
- released: cumulative capacity released/granted by the receiver (cumulative
  credits), <= sent.
- available: window - (sent - released), in [0, window].
- outstanding: sent - released, in [0, window].
- frames_sent/frame budget for Engine.IO-style fragmentation/count limits.
- FIN/RESET terminal state.

Credit exhaustion is a normal waiting condition (try_send False / send_wait),
not an error. Credit violations (grant > sent, overflow, send after FIN,
reset, frame/oversize) are distinct. No unbounded queues or sleeps.
"""

import asyncio


class CreditError(Exception):
    pass


class DirectionCredit:
    def __init__(self, window, max_frames=None, max_frame=None, max_total=(1 << 64) - 1):
        if window <= 0:
            raise ValueError("window must be positive")
        if max_frames is not None and max_frames <= 0:
            raise ValueError("max_frames must be positive")
        if max_frame is not None and max_frame <= 0:
            raise ValueError("max_frame must be positive")
        self.window = int(window)
        self.max_frames = max_frames
        self.max_frame = max_frame
        self.max_total = int(max_total)
        self.sent = 0
        self.received = 0
        self.released = 0
        self.last_grant = 0
        self.frames_sent = 0
        self.fin_sent = False
        self.reset = False
        self._event = asyncio.Event()
        self._event.set()
        self._recompute()

    def _recompute(self):
        self.outstanding = self.sent - self.released
        if self.outstanding < 0 or self.outstanding > self.window:
            raise CreditError("outstanding outside window")
        self.available = self.window - self.outstanding

    def try_send(self, n, frame=1):
        if self.reset:
            raise CreditError("reset")
        if self.fin_sent:
            raise CreditError("send after FIN")
        if n < 0:
            raise CreditError("negative length")
        if self.max_frame is not None and n > self.max_frame:
            raise CreditError("frame exceeds max_frame")
        if self.max_frames is not None and self.frames_sent + frame > self.max_frames:
            raise CreditError("frame budget exceeded")
        if self.sent + n > self.max_total:
            raise CreditError("u64 overflow")
        if n > self.available:
            return False  # normal exhaustion
        self.sent += n
        self.frames_sent += frame
        self._recompute()
        return True

    async def send_wait(self, n, frame=1):
        while not self.try_send(n, frame):
            self._event.clear()
            await self._event.wait()

    def grant(self, cumulative):
        """Receiver grants cumulative released bytes for this direction."""
        if self.reset:
            raise CreditError("reset")
        if cumulative <= self.last_grant:
            return False  # duplicate/stale: do not double count
        if cumulative > self.sent:
            raise CreditError("grant > sent")
        self.last_grant = cumulative
        self.released = cumulative
        self._recompute()
        self._event.set()
        return True

    def receive(self, n):
        if self.reset:
            raise CreditError("reset")
        if n < 0:
            raise CreditError("negative length")
        self.received += n
        return True

    def fin(self):
        if self.reset:
            return
        self.fin_sent = True

    def reset_conn(self):
        self.reset = True
        self._event.set()

    def check_invariants(self):
        assert 0 <= self.available <= self.window, self.available
        assert 0 <= self.outstanding <= self.window, self.outstanding
        assert self.sent >= self.released, (self.sent, self.released)
        assert self.released == self.last_grant, (self.released, self.last_grant)
        assert self.outstanding == self.sent - self.released
        assert self.available == self.window - self.outstanding

    def snapshot(self):
        return {
            "window": self.window,
            "sent": self.sent,
            "received": self.received,
            "released": self.released,
            "last_grant": self.last_grant,
            "available": self.available,
            "outstanding": self.outstanding,
            "frames_sent": self.frames_sent,
            "fin_sent": self.fin_sent,
            "reset": self.reset,
        }


class TwoDirectionCredit:
    """Independent directional accounts (A->B and B->A)."""

    def __init__(self, window, **kw):
        self.ab = DirectionCredit(window, **kw)  # local sends direction 0
        self.ba = DirectionCredit(window, **kw)  # local sends direction 1

    def try_send_ab(self, n, frame=1):
        return self.ab.try_send(n, frame)

    async def send_wait_ab(self, n, frame=1):
        await self.ab.send_wait(n, frame)

    def grant_ab(self, cumulative):
        return self.ab.grant(cumulative)

    def try_send_ba(self, n, frame=1):
        return self.ba.try_send(n, frame)

    async def send_wait_ba(self, n, frame=1):
        await self.ba.send_wait(n, frame)

    def grant_ba(self, cumulative):
        return self.ba.grant(cumulative)


def self_test():
    import asyncio

    async def main():
        # 1. Initial capacity / exhaustion / replenishment.
        d = DirectionCredit(16, max_frame=8, max_frames=100)
        assert d.available == 16 and d.try_send(8) is True and d.try_send(8) is True
        assert d.available == 0 and d.try_send(1) is False
        assert d.grant(16) is True
        assert d.available == 16 and d.try_send(1) is True
        d.check_invariants()

        # 2. Duplicate/stale grants do not double count.
        assert d.grant(16) is False  # duplicate cumulative
        assert d.available == 15  # one byte sent after replenishment
        assert d.grant(15) is False  # stale
        d.check_invariants()

        # 3. Grant > sent is invalid; grants are bounded by sent.
        try:
            d.grant(d.sent + 1)
            raise AssertionError("expected grant>sent error")
        except CreditError:
            pass

        # 4. Frame/oversized/overflow budgets.
        d2 = DirectionCredit(100, max_frame=10, max_frames=2, max_total=1000)
        assert d2.try_send(10) is True
        assert d2.try_send(10) is True
        try:
            d2.try_send(10)  # third frame exceeds max_frames
            raise AssertionError("expected frame budget error")
        except CreditError:
            pass
        try:
            d2.try_send(11)  # exceeds max_frame
            raise AssertionError("expected max_frame error")
        except CreditError:
            pass
        d3 = DirectionCredit(100, max_total=15)
        d3.sent = 10
        d3.available = 5
        try:
            d3.try_send(10)  # would exceed max_total/u64-like bound
            raise AssertionError("expected overflow error")
        except CreditError:
            pass

        # 5. FIN/RESET terminal.
        d4 = DirectionCredit(16)
        d4.fin()
        try:
            d4.try_send(1)
            raise AssertionError("expected send-after-FIN error")
        except CreditError:
            pass
        d5 = DirectionCredit(16)
        d5.reset_conn()
        try:
            d5.try_send(1)
            raise AssertionError("expected reset error")
        except CreditError:
            pass
        try:
            d5.grant(1)
            raise AssertionError("expected reset grant error")
        except CreditError:
            pass

        # 6. Simultaneous directional exhaustion/recovery: one direction's
        # grant must not affect the other.
        td = TwoDirectionCredit(8)
        assert td.try_send_ab(8) is True
        assert td.try_send_ba(8) is True
        assert td.ab.available == 0 and td.ba.available == 0
        assert td.grant_ab(8) is True
        assert td.ab.available == 8 and td.ba.available == 0  # independent
        assert td.try_send_ba(1) is False  # still exhausted
        assert td.try_send_ab(1) is True

        # 7. send_wait resumes after grant (no sleep/unbounded queue).
        d6 = DirectionCredit(4)
        async def producer():
            assert await d6.send_wait(4) is None
            assert d6.available == 0
            d6.grant(4)
            assert await d6.send_wait(1) is None
        await producer()
        d6.check_invariants()

        # 8. Invariant checker after mixed operations.
        d7 = DirectionCredit(32, max_frames=5)
        for _ in range(3):
            assert d7.try_send(10) is True
        assert d7.try_send(4) is False  # 30 sent, 2 available
        assert d7.grant(20) is True
        assert d7.available == 22 and d7.outstanding == 10
        assert d7.try_send(12) is True
        d7.check_invariants()

        print("CREDIT_STATE_SELF_TEST PASS")
        return True

    return asyncio.run(main())


if __name__ == "__main__":
    raise SystemExit(0 if self_test() else 1)