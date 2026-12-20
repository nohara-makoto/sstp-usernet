#!/usr/bin/env python3
# Idle close diagnostic: SOCKS5 connect, send progress, sleep idle+3, then
# (a) recv-only with short timeout (no B) and (b) small B + recv, reporting
# EOF / RST / TIMEOUT / DATA separately. No masked timeouts.
import socket, sys, time

def recv_exact(s, n, tmo):
    s.settimeout(tmo); buf = b""
    while len(buf) < n:
        b = s.recv(n - len(buf))
        if not b: return buf, False
        buf += b
    return buf, True

front = int(sys.argv[1]); tport = int(sys.argv[2]); idle = float(sys.argv[3])
s = socket.create_connection(("127.0.0.1", front), timeout=10)
s.sendall(b"\x05\x01\x00")  # client greeting (SOCKS5 is client-first)
g, ok = recv_exact(s, 2, 10)
assert ok and g == b"\x05\x00", "greeting"
s.sendall(b"\x05\x01\x00\x01" + socket.inet_aton("127.0.0.1") + tport.to_bytes(2, "big"))
rep, ok = recv_exact(s, 10, 10)
assert ok and rep[1] == 0, "socks connect"
s.sendall(b"A" * (1 << 20))  # progress
time.sleep(idle + 3)

def probe(label, tmo=5):
    try:
        s.settimeout(tmo)
        b = s.recv(10)
        if b == b"":
            print(f"  [{label}] EOF (clean FIN)"); return "EOF"
        elif b:
            print(f"  [{label}] DATA ({len(b)}B) -> alive/SURVIVED"); return "DATA"
        else:
            print(f"  [{label}] TIMEOUT (still open)"); return "TIMEOUT"
    except socket.timeout:
        print(f"  [{label}] TIMEOUT (still open)"); return "TIMEOUT"
    except (ConnectionResetError, BrokenPipeError) as e:
        print(f"  [{label}] RESET ({type(e).__name__})"); return "RST"
    except Exception as e:
        print(f"  [{label}] OTHER ({type(e).__name__}: {e})"); return "OTHER"

print(" after idle+3 (recv-only, LONG 5s window, NO send-B):")
r1 = probe("recv-only t=0", 5)
time.sleep(3)
r1b = probe("recv-only t=+3s", 5)
print(f"  RESULT: recv_only={r1}/{r1b} (NO send-B)")