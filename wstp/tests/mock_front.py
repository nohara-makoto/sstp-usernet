import socket, sys, threading
# Correct minimal SOCKS5 front: completes handshake to a target, then holds the
# TCP connection OPEN (never closes, never echoes) -> idle_probe should see a
# poll TIMEOUT -> TIMEOUT_NOT_CLOSED exit 2 (NOT closed-success).
front = int(sys.argv[1]); tport = int(sys.argv[2])
srv = socket.socket(); srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", front)); srv.listen(5)

def recv_exact(c, n):
    buf = b""
    while len(buf) < n:
        b = c.recv(n - len(buf))
        if not b: return None
        buf += b
    return buf

def handle(c):
    try:
        g = recv_exact(c, 3)                 # VER NMETHODS METHOD
        if not g or g[0] != 5: return
        c.sendall(b"\x05\x00")               # no methods
        hdr = recv_exact(c, 4)               # CMD RSV ATYP DST.ADDR
        if not hdr: return
        atyp = hdr[3]
        if atyp == 1: recv_exact(c, 4)
        elif atyp == 3:
            ln = c.recv(1)[0]; recv_exact(c, ln)
        elif atyp == 4: recv_exact(c, 16)
        recv_exact(c, 2)                     # PORT
        c.sendall(b"\x05\x00\x00\x01\x7f\x00\x00\x01" + tport.to_bytes(2, "big"))
        # hold open: never close, never echo
        while True:
            b = c.recv(65536)
            if not b: break
    except OSError:
        pass

while True:
    c, _ = srv.accept(); threading.Thread(target=handle, args=(c,), daemon=True).start()