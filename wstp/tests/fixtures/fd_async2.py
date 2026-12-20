#!/usr/bin/env python3
# Independent asyncio SOCKS5 full-duplex / one-way client (no fixed reader cap).
# Modes: full (send+receive, verifies content), download (receive, verifies content),
#        upload (send, then read server echo/EOF; content verified by harness via sink sha).
# Exit 0 only on correct completion; non-zero on error/mismatch/reset.
# Usage: fd_async2.py <front_port> <target_port> <size> <mode>
import asyncio, sys, hashlib, time

PAT = b"0123456789abcdef"
def pattern(size): return (PAT * (size // 16 + 8))[:size]

async def main():
    front = ("127.0.0.1", int(sys.argv[1])); tport = int(sys.argv[2])
    size = int(sys.argv[3]); mode = sys.argv[4] if len(sys.argv) > 4 else "full"
    r, w = await asyncio.open_connection(*front)
    w.write(b"\x05\x01\x00"); await w.drain()
    assert (await r.readexactly(2)) == b"\x05\x00", "greeting"
    import socket as _s; ipb = _s.inet_aton("127.0.0.1")
    w.write(b"\x05\x01\x00\x01" + ipb + tport.to_bytes(2, "big")); await w.drain()
    assert (await r.readexactly(10))[1] == 0, "socks5 connect failed"
    payload = pattern(size)
    t0 = time.monotonic()
    if mode == "upload":
        w.write(payload); await w.drain()
        try: w.write_eof()
        except Exception: pass
        # read until EOF (sink closes after receiving); content verified by harness via sink sha
        while True:
            b = await r.read(65536)
            if not b: break
        print(f"ASYNC_UPLOAD size={size} elapsed={time.monotonic()-t0:.2f}s")
        sys.exit(0)
    elif mode == "download":
        got = bytearray()
        while len(got) < size:
            b = await r.read(65536)
            if not b: break
            got.extend(b)
        ok = bytes(got) == payload and len(got) == size
        print(f"ASYNC_DOWNLOAD size={size} got={len(got)} ok={ok} elapsed={time.monotonic()-t0:.2f}s")
        sys.exit(0 if ok else 1)
    else:  # full
        sink = bytearray()
        async def reader():
            while True:
                b = await r.read(65536)
                if not b: break
                sink.extend(b)
        async def writer():
            w.write(payload); await w.drain()
            try: w.write_eof()
            except Exception: pass
        await asyncio.gather(asyncio.create_task(writer()), asyncio.create_task(reader()))
        ok = bytes(sink[:size]) == payload and len(sink) >= size
        print(f"ASYNC_FULL size={size} ok={ok} got={len(sink)} elapsed={time.monotonic()-t0:.2f}s")
        sys.exit(0 if ok else 1)

asyncio.run(main())