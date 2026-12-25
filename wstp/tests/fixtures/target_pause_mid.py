#!/usr/bin/env python3
# R41.4: target-side mid-transfer pause fixture.
# Accept connection, read until --pause-after bytes, sleep --pause sec, then continue
# reading/echoing until EOF.  Tests temporary application-level receive stop and resume.
import argparse, os, socket, threading, time


def handle_conn(a, conn, addr):
    print(f"{a.tag} ACCEPT {addr} pause_after={a.pause_after} pause={a.pause}", flush=True)
    conn.settimeout(None)
    total = 0
    try:
        # Read until pause_after bytes (or EOF)
        while total < a.pause_after:
            b = conn.recv(min(65536, a.pause_after - total))
            if not b:
                break
            total += len(b)
            conn.sendall(b)  # echo what we have
        print(f"{a.tag} PAUSE_AT {total} pid={os.getpid()}", flush=True)
        if a.pause > 0:
            time.sleep(a.pause)  # application read stop (no recv)
        print(f"{a.tag} RESUME pid={os.getpid()}", flush=True)
        # Continue reading/echoing until EOF
        while True:
            b = conn.recv(65536)
            if not b:
                break
            total += len(b)
            conn.sendall(b)
    except Exception as e:  # noqa: BLE001
        print(f"{a.tag} ERR {e} bytes={total}", flush=True)
    finally:
        conn.close()
        print(f"{a.tag} DONE bytes={total} pid={os.getpid()}", flush=True)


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
    srv.listen(16)
    print(f"{args.tag} listening on {args.listen} pause_after={args.pause_after} pause={args.pause}", flush=True)
    while True:
        conn, addr = srv.accept()
        threading.Thread(target=handle_conn, args=(args, conn, addr), daemon=True).start()


if __name__ == "__main__":
    main()
