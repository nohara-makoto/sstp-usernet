#!/usr/bin/env python3
"""Full-ab asymmetric backpressure target (R39 P2 fix).

Per connection, concurrently:
  * sender: streams the first SIZE bytes of FILE_B to the client
  * receiver: reads SIZE bytes from the client, validates them against
    FILE_A, and echoes each chunk back

The accept loop is never left after the first connection: each connection is
handled in its own thread, so a connection ending (including a client that
half-closes or aborts) cannot break the next rep.  An optional 5th argument
is a JSONL result path; per-connection events are appended and flushed.
"""
import hashlib
import json
import socket
import sys
import threading
import time


def sha_prefix(path, size):
    h = hashlib.sha256()
    remaining = size
    with open(path, "rb") as f:
        while remaining > 0:
            b = f.read(min(1024 * 1024, remaining))
            if not b:
                break
            h.update(b)
            remaining -= len(b)
    return h.hexdigest()


class Result:
    def __init__(self, path):
        self.f = open(path, "a") if path else None
        self.lock = threading.Lock()

    def ev(self, conn, name, **fields):
        if not self.f:
            return
        rec = {"ev": name, "conn": conn, "mono": round(time.monotonic(), 6),
               "wall_us": time.time() * 1_000_000}
        rec.update(fields)
        line = json.dumps(rec, separators=(",", ":")) + "\n"
        with self.lock:
            self.f.write(line)
            self.f.flush()


def handle(conn, cid, path_b, path_a, size, res, expected_b, expected_a):
    t0 = time.monotonic()
    state = {"sent": 0, "got": 0}
    errors = []
    res.ev(cid, "conn_start", size=size)

    def sender():
        sent = 0
        h = hashlib.sha256()
        try:
            with open(path_b, "rb") as f:
                while sent < size:
                    buf = f.read(min(1024 * 1024, size - sent))
                    if not buf:
                        break
                    conn.sendall(buf)
                    sent += len(buf)
                    h.update(buf)
        except OSError as e:
            errors.append(f"sender: {e!r}")
        state["sent"] = sent
        res.ev(cid, "send_end", bytes=sent, sha256=h.hexdigest(),
              expected_sha256=expected_b,
              match=(sent == size and h.hexdigest() == expected_b),
              elapsed_ms=round((time.monotonic() - t0) * 1000, 3))

    def receiver():
        got = 0
        h = hashlib.sha256()
        first_mismatch = None
        last_good = 0
        try:
            with open(path_a, "rb") as f:
                while got < size:
                    buf = conn.recv(256 * 1024)
                    if not buf:
                        break
                    exp = f.read(len(buf))
                    if first_mismatch is None and exp != buf:
                        for i in range(min(len(buf), len(exp))):
                            if buf[i] != exp[i]:
                                first_mismatch = got + i
                                break
                        if first_mismatch is None and len(buf) != len(exp):
                            first_mismatch = got + min(len(buf), len(exp))
                    h.update(buf)
                    got += len(buf)
                    if first_mismatch is None:
                        last_good = got
                    try:
                        conn.sendall(buf)
                    except OSError as e:
                        errors.append(f"receiver echo: {e!r}")
                        break
        except OSError as e:
            errors.append(f"receiver: {e!r}")
        state["got"] = got
        res.ev(cid, "recv_end", bytes=got, sha256=h.hexdigest(),
              expected_sha256=expected_a, first_mismatch=first_mismatch,
              last_good=last_good,
              match=(got == size and h.hexdigest() == expected_a
                     and first_mismatch is None),
              elapsed_ms=round((time.monotonic() - t0) * 1000, 3))

    # Per-connection order is preserved: B fully, then echo A.  The
    # connection runs in its own thread so this ordering cannot affect other
    # connections or the accept loop.
    sender()
    receiver()
    res.ev(cid, "conn_end", sent_bytes=state["sent"], recv_bytes=state["got"],
          error="; ".join(errors) if errors else None,
          overlap_ms=round((time.monotonic() - t0) * 1000, 3))
    try:
        conn.close()
    except OSError:
        pass


def main():
    port = int(sys.argv[1])
    path_b = sys.argv[2]
    path_a = sys.argv[3]
    size = int(sys.argv[4])
    res = Result(sys.argv[5] if len(sys.argv) > 5 else None)
    expected_b = sha_prefix(path_b, size)
    expected_a = sha_prefix(path_a, size)

    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("127.0.0.1", port))
    s.listen(128)
    print(f"bidirectional target listening on {port} size={size} multi=yes",
          flush=True)

    cid = 0
    lock = threading.Lock()
    while True:
        try:
            conn, addr = s.accept()
        except OSError as e:
            print(f"bidirectional target accept error: {e!r}", flush=True)
            break
        with lock:
            cid += 1
            my = cid
        res.ev(my, "conn_ready", peer=addr[0], peer_port=addr[1])
        threading.Thread(
            target=handle,
            args=(conn, my, path_b, path_a, size, res, expected_b, expected_a),
            daemon=True,
        ).start()


if __name__ == "__main__":
    main()