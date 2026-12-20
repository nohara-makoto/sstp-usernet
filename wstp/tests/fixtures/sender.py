#!/usr/bin/env python3
# Pure download target: send the known position-dependent pattern of `size` bytes
# (same xorshift generator as fd_async2.pattern_gen so the client's strict
# content verification matches), half-close write, drain, close.
# Usage: sender.py <port> <size>
import socket, sys
port = int(sys.argv[1]); size = int(sys.argv[2])
def pattern_bytes(size):
    x = 0x9E37_79B9_7F4A_7C15
    out = bytearray(size)
    for i in range(size):
        x ^= (x << 13) & 0xFFFFFFFFFFFFFFFF
        x ^= x >> 7
        x ^= (x << 17) & 0xFFFFFFFFFFFFFFFF
        out[i] = (x >> 24) & 0xFF
    return bytes(out)
s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", port)); s.listen(5)
c, _ = s.accept()
payload = pattern_bytes(size)
assert len(payload) == size
c.sendall(payload)
try: c.shutdown(socket.SHUT_WR)
except Exception: pass
try:
    while c.recv(65536): pass
except Exception: pass
c.close(); s.close()