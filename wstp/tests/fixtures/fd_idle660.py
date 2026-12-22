#!/usr/bin/env python3
# 660s+ idle + post-idle liveness check through the WSTP front (SOCKS5).
# Keeps the TCP/WS/Yamux session open across the idle (server/front heartbeats),
# then performs a small echo exchange and closes.  Test-only fixture.
import os
import socket
import sys
import time

def recv_exact(s, n):
    buf = b""
    while len(buf) < n:
        b = s.recv(n - len(buf))
        if not b:
            raise EOFError(f"EOF after {len(buf)}/{n}")
        buf += b
    return buf

def main():
    front = int(sys.argv[1])
    target = int(sys.argv[2])
    idle = float(sys.argv[3]) if len(sys.argv) > 3 else 660.0
    t0 = time.monotonic()
    try:
        s = socket.create_connection(("127.0.0.1", front), timeout=10)
        s.sendall(b"\x05\x01\x00")  # SOCKS5 no auth
        resp = s.recv(2)
        if resp != b"\x05\x00":
            raise OSError(f"SOCKS5 auth reply {resp!r}")
        req = b"\x05\x01\x00\x01" + socket.inet_aton("127.0.0.1") + target.to_bytes(2, "big")
        s.sendall(req)
        head = s.recv(4)
        if len(head) < 4 or head[1] != 0:
            raise OSError(f"SOCKS5 connect reply {head!r}")
        # SOCKS5 CONNECT reply is 4-byte header + address + port (IPv4: 10 bytes).
        # Read the full reply so the trailing address/port are not mistaken for echo.
        atyp = head[3]
        if atyp == 1:
            s.recv(6)
        elif atyp == 4:
            s.recv(18)
        elif atyp == 3:
            n = s.recv(1)[0]
            s.recv(n + 2)
        else:
            raise OSError(f"unexpected SOCKS5 atyp {atyp}")
        # Pre-idle echo.
        pre = b"pre-" + os.urandom(64)
        s.sendall(pre)
        if recv_exact(s, len(pre)) != pre:
            raise OSError("pre-idle echo mismatch")
        print("PRE_OK=1", flush=True)
        # Keep the session open; the server/front heartbeats should keep it alive.
        time.sleep(idle)
        # Post-idle echo (same session).
        post = b"post-" + os.urandom(64)
        s.sendall(post)
        if recv_exact(s, len(post)) != post:
            raise OSError("post-idle echo mismatch")
        print("POST_OK=1", flush=True)
        print(f"IDLE_SECONDS={time.monotonic() - t0 - 0:.1f}", flush=True)
        s.close()
        print("IDLE_RESULT=PASS", flush=True)
    except Exception as e:
        print(f"ERROR={type(e).__name__}: {e}", flush=True)
        print("IDLE_RESULT=FAIL", flush=True)
        sys.exit(1)

if __name__ == "__main__":
    main()