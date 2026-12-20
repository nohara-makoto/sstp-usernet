#!/usr/bin/env python3
# Pure upload target: read until client EOF, report got byte count + sha256.
# Usage: sink.py <port> <outfile>   (writes "<got> <sha256hex>" to outfile)
import socket, sys, hashlib
port = int(sys.argv[1]); out = sys.argv[2]
s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", port)); s.listen(5)
c, _ = s.accept()
h = hashlib.sha256(); got = 0
while True:
    b = c.recv(65536)
    if not b: break
    got += len(b); h.update(b)
c.close(); s.close()
open(out, "w").write(f"{got} {h.hexdigest()}\n")