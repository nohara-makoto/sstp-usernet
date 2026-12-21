#!/usr/bin/env python3
"""Upload target using a pre-generated expected payload file.

Usage: sink_file.py <port> <expected_file> <size> <count_file>

Reads the client stream, compares it byte-by-byte with the first SIZE bytes of
EXPECTED_FILE, and streams SHA-256 of both sides.  Logs JSONL progress/total/
eof/final events compatible with the transfer classifier.  No full-data
retention; the expected file is read sequentially.  Writes the final
"<got> <sha256>" count file for harness compatibility.
"""
import hashlib
import json
import signal
import socket
import sys
import time

PROGRESS = 1024 * 1024


def emit(ev, **fields):
    rec = {"ev": ev, "t": round(time.monotonic(), 6)}
    rec.update(fields)
    print(json.dumps(rec, separators=(",", ":")), flush=True)


def main():
    port = int(sys.argv[1])
    expected_path = sys.argv[2]
    size = int(sys.argv[3])
    count_path = sys.argv[4]
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", port))
    srv.listen(8)
    print(f"sink_file listening on {port} expected={expected_path} size={size}", flush=True)
    conn, _ = srv.accept()

    got = 0
    sha = hashlib.sha256()
    exp_sha = hashlib.sha256()
    first_mismatch = None
    mismatch_seen = False
    last_good = 0
    next_report = PROGRESS
    eof_time = None
    start = time.monotonic()
    finalized = False

    def finalize(reason):
        nonlocal finalized
        if finalized:
            return
        finalized = True
        emit("final", reason=reason, got=got, expected=size,
             sha256=sha.hexdigest(), expected_sha256=exp_sha.hexdigest(),
             match=(not mismatch_seen and got == size),
             first_mismatch=first_mismatch, last_good=last_good,
             eof=eof_time is not None,
             elapsed=round(time.monotonic() - start, 6))
        try:
            with open(count_path, "w") as f:
                f.write(f"{got} {sha.hexdigest()}\n")
        except OSError:
            pass

    def on_term(signum, frame):
        finalize("sigterm")
        raise SystemExit(0)

    signal.signal(signal.SIGTERM, on_term)
    signal.signal(signal.SIGINT, on_term)

    try:
        with open(expected_path, "rb") as ef:
            while got < size:
                chunk = conn.recv(256 * 1024)
                if not chunk:
                    eof_time = time.monotonic()
                    emit("eof", got=got, expected=size,
                         sha256=sha.hexdigest(), expected_sha256=exp_sha.hexdigest(),
                         match=(not mismatch_seen and got == size),
                         first_mismatch=first_mismatch, last_good=last_good,
                         elapsed=round(eof_time - start, 6))
                    break
                exp = ef.read(len(chunk))
                if first_mismatch is None and exp != chunk:
                    for i in range(min(len(chunk), len(exp))):
                        if chunk[i] != exp[i]:
                            first_mismatch = got + i
                            break
                    if first_mismatch is None and len(chunk) != len(exp):
                        first_mismatch = got + min(len(chunk), len(exp))
                    mismatch_seen = True
                sha.update(chunk)
                exp_sha.update(exp)
                got += len(chunk)
                if got >= next_report:
                    good = (not mismatch_seen)
                    if good:
                        last_good = got
                    emit("progress", got=got, expected=size,
                         sha256=sha.hexdigest(), expected_sha256=exp_sha.hexdigest(),
                         match=good, first_mismatch=first_mismatch,
                         last_good=last_good,
                         elapsed=round(time.monotonic() - start, 6))
                    next_report += PROGRESS
                if got >= size and not mismatch_seen and sha.hexdigest() == exp_sha.hexdigest():
                    last_good = got
                    emit("total", got=got, expected=size,
                         sha256=sha.hexdigest(), expected_sha256=exp_sha.hexdigest(),
                         match=True, first_mismatch=None, last_good=last_good,
                         elapsed=round(time.monotonic() - start, 6))
        if got >= size:
            # Wait for the client FIN/EOF before closing so the upload test
            # observes half-close propagation, not just an independent server
            # close.  Extra bytes beyond the expected size are counted but do
            # not change the completed total.
            extra = 0
            while True:
                chunk = conn.recv(256 * 1024)
                if not chunk:
                    eof_time = time.monotonic()
                    emit("eof", got=size, expected=size,
                         sha256=sha.hexdigest(), expected_sha256=exp_sha.hexdigest(),
                         match=(not mismatch_seen and sha.hexdigest() == exp_sha.hexdigest()),
                         first_mismatch=first_mismatch, last_good=last_good,
                         extra=extra,
                         elapsed=round(eof_time - start, 6))
                    break
                extra += len(chunk)
    except (ConnectionResetError, OSError) as e:
        emit("error", error=type(e).__name__, got=got,
             first_mismatch=first_mismatch, last_good=last_good)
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