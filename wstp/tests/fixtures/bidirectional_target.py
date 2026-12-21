#!/usr/bin/env python3
"""Independent bidirectional target: send payload-b (first SIZE bytes), then
echo payload-a.  Used by fd_async3.py full-ab so both directions carry data
simultaneously and the client can verify B and the echoed A."""
import socket
import sys


def main():
    port = int(sys.argv[1])
    path_b = sys.argv[2]
    path_a = sys.argv[3]
    size = int(sys.argv[4])
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("127.0.0.1", port))
    s.listen(8)
    print(f"bidirectional target listening on {port} size={size}", flush=True)
    conn, _ = s.accept()
    try:
        with open(path_b, "rb") as fb:
            remaining = size
            while remaining > 0:
                buf = fb.read(min(1024 * 1024, remaining))
                if not buf:
                    break
                conn.sendall(buf)
                remaining -= len(buf)
        # Echo A (the client's upload) until the client half-closes/closes.
        while True:
            buf = conn.recv(256 * 1024)
            if not buf:
                break
            conn.sendall(buf)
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