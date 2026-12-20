import socket, sys, time
front = int(sys.argv[1]); tport = int(sys.argv[2]); total = int(sys.argv[3]); gap = float(sys.argv[4])
s = socket.create_connection(("127.0.0.1", front), timeout=10)
s.sendall(b"\x05\x01\x00"); assert s.recv(2) == b"\x05\x00"
import socket as _s
s.sendall(b"\x05\x01\x00\x01" + _s.inet_aton("127.0.0.1") + tport.to_bytes(2, "big"))
assert s.recv(10)[1] == 0
chunk = 1 << 20; blk = b"0123456789abcdef" * (chunk // 16); sent = 0
while sent < total:
    n = min(chunk, total - sent); s.sendall(blk[:n]); sent += n; time.sleep(gap)
try: s.shutdown(socket.SHUT_WR)
except Exception: pass
sys.exit(0 if sent == total else 1)