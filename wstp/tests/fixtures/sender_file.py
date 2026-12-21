#!/usr/bin/env python3
"""Download target using a pre-generated payload file.

Usage: sender_file.py <port> <file> <size>

Sends the first SIZE bytes of FILE, half-closes the write side, drains until
the peer closes, and closes.  Streaming; no full-payload retention.
"""
import socket
import sys


def main():
    port = int(sys.argv[1])
    path = sys.argv[2]
    size = int(sys.argv[3])
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("127.0.0.1", port))
    s.listen(8)
    print(f"sender_file listening on {port} file={path} size={size}", flush=True)
    conn, _ = s.accept()
    try:
        sent = 0
        with open(path, "rb") as f:
            while sent < size:
                buf = f.read(min(1024 * 1024, size - sent))
                if not buf:
                    break
                conn.sendall(buf)
                sent += len(buf)
        try:
            conn.shutdown(socket.SHUT_WR)
        except OSError:
            pass
        try:
            while conn.recv(65536):
                pass
        except OSError:
            pass
    finally:
        try:
            conn.close()
        except OSError:
            pass
        s.close()


if __name__ == "__main__":
    main()
