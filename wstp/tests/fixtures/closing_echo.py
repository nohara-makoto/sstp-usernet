#!/usr/bin/env python3
# R42 closing echo: echo data back then close the connection (for EOF/half-close tests).
import argparse, socket, threading, sys

def handle(conn, addr):
    total = 0
    try:
        while True:
            b = conn.recv(65536)
            if not b:
                break
            total += len(b)
            conn.sendall(b)
    except Exception as e:
        pass
    finally:
        conn.close()
        print(f"CLOSE bytes={total}", flush=True)

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--listen", required=True)
    a = ap.parse_args()
    host, port = a.listen.rsplit(":", 1)
    srv = socket.socket()
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind((host, int(port)))
    srv.listen(64)
    print(f"CLOSE_ECHO listening on {a.listen}", flush=True)
    while True:
        conn, addr = srv.accept()
        threading.Thread(target=handle, args=(conn, addr), daemon=True).start()

if __name__ == "__main__":
    main()
