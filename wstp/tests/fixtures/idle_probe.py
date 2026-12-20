#!/usr/bin/env python3
# Idle-session probe: after sending progress, wait well past idle_sec, then
# verify the relay CLOSED the idle session (progress-based idle), with correct
# distinction of close reasons (P5).
#
# P5 fixes vs old version:
#  - Distinguishes clean EOF (FIN), RST/BrokenPipe, recv Timeout, data-received
#    (SURVIVED), and other errors. A bare read Timeout is NOT treated as
#    closed-success (old code did: any exception -> CLOSED).
#  - SOCKS5 greeting/connect replies tolerate partial reads (read_exact loop).
#
# Exit: 0 = closed as expected (EOF or RST); 1 = SURVIVED (still open/data);
#       2 = inconclusive (timeout/other - NOT closed-success).
# Last line contract (for p3_timeout_regressions.sh): exactly "CLOSED",
# "SURVIVED", "TIMEOUT_NOT_CLOSED", or "OTHER". A reason= line is printed
# before the final line so EOF vs RST vs timeout stay distinguishable.
import socket, sys, time

def recv_exact(s, n, tmo):
    s.settimeout(tmo)
    buf = b""
    while len(buf) < n:
        b = s.recv(n - len(buf))
        if not b:
            return buf, False  # EOF before n bytes
        buf += b
    return buf, True

def main():
    front = int(sys.argv[1]); tport = int(sys.argv[2]); idle = float(sys.argv[3])
    s = socket.create_connection(("127.0.0.1", front), timeout=10)
    try:
        # SOCKS5 is client-first: send greeting, THEN read the reply.
        s.sendall(b"\x05\x01\x00")
        g, ok = recv_exact(s, 2, 10)
        if not ok or g != b"\x05\x00":
            print("reason=other (greeting)"); print("OTHER"); sys.exit(2)
        import socket as _s
        s.sendall(b"\x05\x01\x00\x01" + _s.inet_aton("127.0.0.1") + tport.to_bytes(2, "big"))
        rep, ok = recv_exact(s, 10, 10)
        if not ok or rep[1] != 0:
            print("reason=other (socks connect)"); print("OTHER"); sys.exit(2)
    except (socket.timeout, TimeoutError, OSError) as e:
        print(f"reason=other (handshake: {type(e).__name__})"); print("OTHER"); sys.exit(2)
    s.sendall(b"A" * (1 << 20))       # some progress (keep session alive up to here)
    # Wait past idle_sec, then poll recv-only (NO send-B: a large/partial send can
    # confound the close observation). Poll until clean FIN/RST (closed) or a
    # deadline past the observed closure window. Classify every outcome distinctly.
    import time as _t
    _t.sleep(idle + 3)                       # baseline past idle_sec
    deadline = _t.monotonic() + 9          # poll window to catch observed closure lag (FIN by ~idle+11)
    s.settimeout(2)
    while _t.monotonic() < deadline:
        try:
            b = s.recv(10)
            if b == b"":
                print("reason=eof (clean FIN after idle)")
                print("CLOSED"); sys.exit(0)
            elif b:
                print(f"reason=data after idle ({len(b)}B) - session alive")
                print("SURVIVED"); sys.exit(1)
            else:
                continue  # empty recv without EOF shouldn't happen; keep polling
        except socket.timeout:
            pass  # still open; keep polling until deadline
        except (ConnectionResetError, BrokenPipeError):
            print("reason=reset (abrupt close after idle)")
            print("CLOSED"); sys.exit(0)
        except Exception as e:
            print(f"reason=other ({type(e).__name__}: {e})")
            print("OTHER"); sys.exit(2)
    # deadline reached with no FIN/RST and no data: still open, NOT closed.
    print("reason=timeout (still open past idle+deadline, NOT closed)")
    print("TIMEOUT_NOT_CLOSED"); sys.exit(2)

if __name__ == "__main__":
    main()