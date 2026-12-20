import socket, sys, time
front = int(sys.argv[1]); tport = int(sys.argv[2]); idle = float(sys.argv[3])
s = socket.create_connection(("127.0.0.1", front), timeout=10)
s.sendall(b"\x05\x01\x00"); assert s.recv(2) == b"\x05\x00"
import socket as _s
s.sendall(b"\x05\x01\x00\x01" + _s.inet_aton("127.0.0.1") + tport.to_bytes(2, "big"))
assert s.recv(10)[1] == 0
s.sendall(b"A" * (1 << 20))       # some progress
time.sleep(idle + 3)              # idle well past idle_sec
try:
    s.sendall(b"B" * (1 << 20)); s.settimeout(3); s.recv(10)
    print("SURVIVED"); sys.exit(1)
except Exception:
    print("CLOSED"); sys.exit(0)