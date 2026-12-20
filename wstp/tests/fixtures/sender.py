#!/usr/bin/env python3
# Pure download target: send the known repeating pattern of `size` bytes,
# half-close write, drain, close. Pattern matches the client's expected payload.
# Usage: sender.py <port> <size>
import socket, sys
port = int(sys.argv[1]); size = int(sys.argv[2])
s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", port)); s.listen(5)
c, _ = s.accept()
payload = (b"0123456789abcdef" * (size // 16 + 8))[:size]
assert len(payload) == size
c.sendall(payload)
try: c.shutdown(socket.SHUT_WR)
except Exception: pass
try:
    while c.recv(65536): pass
except Exception: pass
c.close(); s.close()