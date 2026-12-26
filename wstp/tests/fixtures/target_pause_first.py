#!/usr/bin/env python3
# R41.5 isolation fixture: pause the FIRST accepted connection for --pause sec,
# then serve all connections normally. Tests that pausing one connection does not
# block others through the shared front/server (per-connection isolation).
import argparse, os, socket, threading, time

_state = {"count": 0, "lock": threading.Lock()}


def handle_conn(a, conn, addr):
    with _state["lock"]:
        _state["count"] += 1
        idx = _state["count"] - 1
    print(f"{a.tag} ACCEPT idx={idx} addr={addr} pause_after={a.pause_after} pause={a.pause}", flush=True)
    conn.settimeout(None)
    total = 0
    try:
        if idx == 0:
            # Pause this one connection after pause_after bytes for pause sec
            while total < a.pause_after:
                b = conn.recv(min(65536, a.pause_after - total))
                if not b:
                    break
                total += len(b)
                conn.sendall(b)
            print(f"{a.tag} PAUSE_AT idx=0 bytes={total} pid={os.getpid()}", flush=True)
            if a.pause > 0:
                time.sleep(a.pause)
            print(f"{a.tag} RESUME idx=0 bytes={total}", flush=True)
            while True:
                b = conn.recv(65536)
                if not b:
                    break
                total += len(b)
                conn.sendall(b)
        else:
            # Normal echo for all other connections
            while True:
                b = conn.recv(65536)
                if not b:
                    break
                total += len(b)
                conn.sendall(b)
    except Exception as e:  # noqa: BLE001
        print(f"{a.tag} ERR idx={idx} {e} bytes={total}", flush=True)
    finally:
        conn.close()
        print(f"{a.tag} DONE idx={idx} bytes={total} pid={os.getpid()}", flush=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--listen", required=True)
    ap.add_argument("--pause-after", type=int, default=1048576)
    ap.add_argument("--pause", type=float, default=3.0)
    ap.add_argument("--tag", default="T")
    args = ap.parse_args()
    host, port = args.listen.rsplit(":", 1)
    srv = socket.socket()
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind((host, int(port)))
    srv.listen(64)
    print(f"{args.tag} listening on {args.listen} pause_after={args.pause_after} pause={args.pause}", flush=True)
    while True:
        conn, addr = srv.accept()
        threading.Thread(target=handle_conn, args=(args, conn, addr), daemon=True).start()


if __name__ == "__main__":
    main()
