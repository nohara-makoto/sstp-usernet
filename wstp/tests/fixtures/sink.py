#!/usr/bin/env python3
# Upload target with streaming, position-dependent integrity observations.
#
# Usage: sink.py <port> <count_file> [expected_total]
#
# Reads the client stream, maintains a streaming SHA-256, and compares every
# received byte against the same position-dependent xorshift pattern used by
# fd_async2.py. No full-data retention: the expected bytes are generated on
# the fly and the expected SHA is updated in parallel. Logs are flushed
# immediately so a harness timeout still leaves the last good position.
#
# Events (one JSON object per line, stdout, flushed):
#   progress every 1 MiB: got, want, sha256, expected_sha256, match,
#                        first_mismatch, elapsed
#   total   when got == expected_total (if provided)
#   eof     when the peer half-closed/closed the read side
#   final   on SIGTERM (harness timeout/cleanup): last good position
# The count file keeps the existing "<got> <sha256>" format for compatibility.
import hashlib
import json
import signal
import socket
import sys
import time

MASK = 0xFFFFFFFFFFFFFFFF
SEED = 0x9E3779B97F4A7C15


class Pattern:
    def __init__(self, seed: int) -> None:
        self.x = seed

    def next(self) -> int:
        self.x ^= (self.x << 13) & MASK
        self.x ^= self.x >> 7
        self.x ^= (self.x << 17) & MASK
        return (self.x >> 24) & 0xFF


def emit(ev: str, **fields) -> None:
    rec = {"ev": ev, "t": round(time.monotonic(), 6)}
    rec.update(fields)
    print(json.dumps(rec, separators=(",", ":")), flush=True)


def main() -> int:
    port = int(sys.argv[1])
    out_path = sys.argv[2]
    expected = int(sys.argv[3]) if len(sys.argv) > 3 else None

    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", port))
    srv.listen(8)
    print(f"sink listening on {port} expected={expected}", flush=True)
    conn, _ = srv.accept()

    got = 0
    sha = hashlib.sha256()
    exp_sha = hashlib.sha256()
    pattern = Pattern(SEED)
    first_mismatch: int | None = None
    mismatch_seen = False
    eof_time: float | None = None
    start = time.monotonic()
    next_report = 1024 * 1024
    finalized = False

    def finalize(reason: str) -> None:
        nonlocal finalized
        if finalized:
            return
        finalized = True
        emit(
            "final",
            reason=reason,
            got=got,
            expected=expected,
            sha256=sha.hexdigest(),
            expected_sha256=exp_sha.hexdigest(),
            match=not mismatch_seen and (expected is None or got == expected),
            first_mismatch=first_mismatch,
            eof=eof_time is not None,
            elapsed=round(time.monotonic() - start, 6),
        )
        try:
            with open(out_path, "w") as f:
                f.write(f"{got} {sha.hexdigest()}\n")
        except OSError:
            pass

    def on_term(signum, frame):
        finalize("sigterm")
        raise SystemExit(0)

    signal.signal(signal.SIGTERM, on_term)
    signal.signal(signal.SIGINT, on_term)

    try:
        while True:
            chunk = conn.recv(65536)
            if not chunk:
                eof_time = time.monotonic()
                emit(
                    "eof",
                    got=got,
                    expected=expected,
                    sha256=sha.hexdigest(),
                    expected_sha256=exp_sha.hexdigest(),
                    match=not mismatch_seen and (expected is None or got == expected),
                    first_mismatch=first_mismatch,
                    elapsed=round(eof_time - start, 6),
                )
                break
            now = time.monotonic()
            for b in chunk:
                exp = pattern.next()
                if first_mismatch is None and b != exp:
                    first_mismatch = got
                    mismatch_seen = True
                # Expected stream advances with the received offset so the
                # expected SHA is the SHA of the pattern prefix of length got.
                exp_sha.update(bytes((exp,)))
            sha.update(chunk)
            got += len(chunk)
            if expected is not None and got >= expected:
                emit(
                    "total",
                    got=got,
                    expected=expected,
                    sha256=sha.hexdigest(),
                    expected_sha256=exp_sha.hexdigest(),
                    match=not mismatch_seen and got == expected,
                    first_mismatch=first_mismatch,
                    elapsed=round(now - start, 6),
                )
                # Keep reading/consuming until EOF so the upload client's
                # read-until-EOF can complete; the total event is the
                # DATA_COMPLETE observation.
            while expected is not None and got >= expected and next_report <= got:
                next_report += 1024 * 1024
            if got >= next_report:
                next_report += 1024 * 1024
                emit(
                    "progress",
                    got=got,
                    expected=expected,
                    sha256=sha.hexdigest(),
                    expected_sha256=exp_sha.hexdigest(),
                    match=not mismatch_seen,
                    first_mismatch=first_mismatch,
                    elapsed=round(now - start, 6),
                )
    except (ConnectionResetError, OSError) as e:
        emit("error", error=type(e).__name__, got=got, first_mismatch=first_mismatch)
    finally:
        finalize("eof" if eof_time is not None else "close")
        try:
            conn.close()
        except OSError:
            pass
        try:
            srv.close()
        except OSError:
            pass
    return 0


if __name__ == "__main__":
    sys.exit(main())