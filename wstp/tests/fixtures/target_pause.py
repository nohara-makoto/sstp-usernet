#!/usr/bin/env python3
# P3 target-side read pause fixture: accept connections, stop the application
# read for --pause seconds (no recv call), then read until EOF and echo back.
# Optional --b streams B concurrently with the echoed A so a bidir/full-ab
# client matches the target's real send/receive spec.  Test fixture only.
import argparse
import os
import socket
import threading
import time


def handle_conn(a, conn, addr):
    print(f"{a.tag} ACCEPT {addr} pid={os.getpid()} pause={a.pause}", flush=True)
    if a.b:
        def b_sender():
            try:
                remaining = a.b_limit if a.b_limit > 0 else None
                with open(a.b, "rb") as f:
                    while True:
                        want = 256 * 1024
                        if remaining is not None:
                            if remaining <= 0:
                                break
                            want = min(want, remaining)
                        buf = f.read(want)
                        if not buf:
                            break
                        conn.sendall(buf)
                        if remaining is not None:
                            remaining -= len(buf)
            except Exception as e:  # noqa: BLE001 - fixture diagnostic
                print(f"{a.tag} B_SEND_ERR {e}", flush=True)
        threading.Thread(target=b_sender, name="b-sender", daemon=True).start()
    if a.pause > 0:
        time.sleep(a.pause)  # application read stop; no recv during this window
    conn.settimeout(None)
    total = 0
    try:
        while True:
            b = conn.recv(65536)
            if not b:
                break
            total += len(b)
            conn.sendall(b)
    except Exception as e:  # noqa: BLE001 - fixture diagnostic
        print(f"{a.tag} ERR {e} bytes={total}", flush=True)
    finally:
        conn.close()
        print(f"{a.tag} DONE bytes={total} pid={os.getpid()}", flush=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--listen", default="127.0.0.1:19099")
    ap.add_argument("--pause", type=float, default=660.0)
    ap.add_argument("--tag", default="target-pause")
    ap.add_argument("--b-limit", type=int, default=0,
                    help="send at most this many bytes of --b (0 = whole file)")
    ap.add_argument("--b", default="",
                    help="optional B payload path: sent concurrently with the "
                         "echoed A so a bidir/full-ab client matches the "
                         "target's real send/receive spec")
    a = ap.parse_args()
    host, port_s = a.listen.rsplit(":", 1)
    port = int(port_s)
    s = socket.socket()
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind((host, port))
    s.listen(64)
    print(f"{a.tag} LISTEN {host}:{port} pid={os.getpid()} pause={a.pause}", flush=True)
    while True:
        try:
            conn, addr = s.accept()
        except OSError:
            break
        threading.Thread(target=handle_conn, args=(a, conn, addr), daemon=True).start()


if __name__ == "__main__":
    main()
