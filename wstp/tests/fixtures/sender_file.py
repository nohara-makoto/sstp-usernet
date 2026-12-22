#!/usr/bin/env python3
"""Download target using a pre-generated payload file.

Usage: sender_file.py <port> <file> <size>

Sends the first SIZE bytes of FILE, half-closes the write side, drains until
the peer closes, and closes.  Streaming; no full-payload retention.  When
FD_RATE_MIB_B is set (MiB/s), the sender is paced from its own start time in
16 KiB chunks so the effective throughput matches the requested rate closely.
"""
import os
import socket
import sys
import time


def main():
    port = int(sys.argv[1])
    path = sys.argv[2]
    size = int(sys.argv[3])
    rate = float(os.environ.get("FD_RATE_MIB_B", "0") or 0) * 1024 * 1024
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("127.0.0.1", port))
    s.listen(8)
    print(f"sender_file listening on {port} file={path} size={size} "
          f"rate_mib_s={(rate / 1024 / 1024) if rate else 0}", flush=True)
    conn, _ = s.accept()
    try:
        sent = 0
        t0 = time.monotonic()
        chunk = 16 * 1024 if rate > 0 else 1024 * 1024
        with open(path, "rb") as f:
            while sent < size:
                buf = f.read(min(chunk, size - sent))
                if not buf:
                    break
                conn.sendall(buf)
                sent += len(buf)
                if rate > 0:
                    # Pace the download sender against its own start time.
                    target = t0 + sent / rate
                    now = time.monotonic()
                    if now < target:
                        time.sleep(target - now)
        t0 = time.monotonic()
        shut_ok = True
        shut_err = None
        try:
            conn.shutdown(socket.SHUT_WR)
        except OSError as e:
            shut_ok = False
            shut_err = e.errno
            print(f"SENDER_SHUTDOWN ok=False errno={shut_err} err={e.strerror} "
                  f"elapsed={time.monotonic()-t0:.6f}", flush=True)
        else:
            print(f"SENDER_SHUTDOWN ok=True errno=0 "
                  f"elapsed={time.monotonic()-t0:.6f}", flush=True)
        t1 = time.monotonic()
        recv_eof = False
        recv_err = None
        try:
            while conn.recv(65536):
                pass
            recv_eof = True
        except OSError as e:
            recv_err = e.errno
        print(f"SENDER_RECV eof={recv_eof} errno={recv_err} "
              f"elapsed={time.monotonic()-t1:.6f}", flush=True)
    finally:
        t2 = time.monotonic()
        try:
            conn.close()
        except OSError as e:
            print(f"SENDER_CLOSE ok=False errno={e.errno} err={e.strerror} "
                  f"elapsed={time.monotonic()-t2:.6f}", flush=True)
        else:
            print(f"SENDER_CLOSE ok=True elapsed={time.monotonic()-t2:.6f}", flush=True)
        s.close()


if __name__ == "__main__":
    main()