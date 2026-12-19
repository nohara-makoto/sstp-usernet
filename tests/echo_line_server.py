#!/usr/bin/env python3
"""Line-based TCP echo server for R22 interactive latency tests.

Reads newline-delimited chunks and echoes each line back unchanged. Used as
the destination behind SOCKS5/HTTP CONNECT so request/response RTT can be
measured without interpreting any application protocol.
"""
import socket
import threading
import sys

MAX_LINE = 16384


def handle(conn):
    # Disable Nagle on the echo connection so measured RTT is not inflated
    # by delayed-ACK/Nagle interactions at 100 ms cadence.
    try:
        conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    except OSError:
        pass
    buf = b""
    try:
        while True:
            data = conn.recv(65536)
            if not data:
                break
            buf += data
            while b"\n" in buf:
                line, buf = buf.split(b"\n", 1)
                if len(line) > MAX_LINE:
                    return
                conn.sendall(line + b"\n")
    except OSError:
        pass
    finally:
        try:
            conn.close()
        except OSError:
            pass


def main():
    port = int(sys.argv[1])
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", port))
    srv.listen(128)
    while True:
        conn, _ = srv.accept()
        threading.Thread(target=handle, args=(conn,), daemon=True).start()


if __name__ == "__main__":
    main()