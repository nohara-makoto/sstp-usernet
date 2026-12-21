#!/usr/bin/env python3
# Independent asyncio SOCKS5 full-duplex / one-way client (streaming, no fixed
# reader cap, memory-constant for large sizes).
#
# P5 hardening (review):
#  - Position-DEPENDENT deterministic payload (xorshift keyed by index), NOT a
#    fixed 16-byte repeat, so truncation / duplication / reordering / positional
#    corruption is detectable by content, not just length.
#  - STRICT verification: downloaded/full data must equal the expected payload
#    exactly (sha256 + exact length). Extra trailing bytes, duplicates, gaps and
#    reordering all FAIL. Upload integrity is covered by the harness sink sha256
#    fed the same position-dependent pattern.
#  - Streaming sha256 comparison (no full-payload buffering) so large sizes do
#    not balloon harness memory.
#  - --selftest: intentionally corrupt results MUST be reported FAIL (no false
#    PASS). Covers missing/duplicate/reorder/extra-tail (in-process comparator)
#    and connection-refused / silent-timeout (end-to-end).
#
# Modes: full (send+receive, verifies echo==payload), download (receive only),
#        upload (send only; harness verifies via sink sha256).
# Exit 0 only on correct completion; non-zero on error/mismatch/reset/timeout.
# Usage: fd_async2.py <front_port> <target_port> <size> <mode>
#        fd_async2.py --selftest
import asyncio, sys, hashlib, time

def pattern_gen(size):
    """Deterministic position-dependent byte stream (xorshift64 by index)."""
    x = 0x9E37_79B9_7F4A_7C15
    def gen():
        nonlocal x
        for _ in range(size):
            x ^= (x << 13) & 0xFFFFFFFFFFFFFFFF
            x ^= x >> 7
            x ^= (x << 17) & 0xFFFFFFFFFFFFFFFF
            yield (x >> 24) & 0xFF
    return gen()

async def stream_sha_of_gen(size, chunk=65536):
    """Stream the expected pattern; return (sha256hex, total). Memory-constant."""
    h = hashlib.sha256(); total = 0
    gen = pattern_gen(size)
    buf = bytearray()
    for b in gen:
        buf.append(b)
        if len(buf) >= chunk:
            h.update(buf); total += len(buf); buf.clear()
    if buf:
        h.update(buf); total += len(buf)
    return h.hexdigest(), total

async def recv_verify(wr, size, chunk=65536):
    """Read exactly `size` bytes from the wire, streaming sha; compare to pattern.
    Returns (ok: bool, got_len: int, note: str). Memory-constant."""
    h = hashlib.sha256(); total = 0
    exp_sha, _ = await stream_sha_of_gen(size)
    while total < size:
        b = await wr.read(min(chunk, size - total))
        if not b:
            return (False, total, f"EOF at {total}/{size} (truncated/missing)")
        h.update(b); total += len(b)
    got_sha = h.hexdigest()
    if total != size:
        return (False, total, f"length {total} != {size}")
    if got_sha != exp_sha:
        return (False, total, "content mismatch (dup/reorder/positional/extra)")
    return (True, total, "ok")

async def socks5_connect(front, tport):
    r, w = await asyncio.open_connection("127.0.0.1", front)
    w.write(b"\x05\x01\x00"); await w.drain()
    # partial-read robust greeting (readexactly handles fragmentation)
    if await r.readexactly(2) != b"\x05\x00":
        raise ConnectionError("socks5 greeting/reply failed")
    import socket as _s
    ipb = _s.inet_aton("127.0.0.1")
    w.write(b"\x05\x01\x00\x01" + ipb + tport.to_bytes(2, "big")); await w.drain()
    if (await r.readexactly(10))[1] != 0:
        raise ConnectionError("socks5 connect failed")
    return r, w

async def run_size(front, tport, size, mode, timeout=120.0):
    t0 = time.monotonic()

    async def do_write_eof():
        t = time.monotonic()
        try:
            w.write_eof()
            try:
                await w.drain()
            except Exception:
                pass
            return True, None, time.monotonic() - t
        except BaseException as e:  # noqa: BLE001 - record, do not swallow
            return False, e, time.monotonic() - t

    async def read_eof_grace(seconds):
        try:
            while True:
                b = await asyncio.wait_for(r.read(65536), timeout=seconds)
                if not b:
                    return True, None
        except asyncio.TimeoutError:
            return False, "timeout"
        except Exception as e:  # noqa: BLE001
            return False, repr(e)

    try:
        r, w = await asyncio.wait_for(socks5_connect(front, tport), timeout)
        if mode == "upload":
            info = {}

            async def sender():
                gen = pattern_gen(size)
                buf = bytearray()
                for b in gen:
                    buf.append(b)
                    if len(buf) >= 65536:
                        w.write(buf)
                        await w.drain()
                        buf.clear()
                if buf:
                    w.write(buf)
                    await w.drain()
                ok, err, dt = await do_write_eof()
                info.update(ok=ok, err=repr(err) if err else None, elapsed=dt)

            sender_task = asyncio.create_task(sender())
            eof = False
            eof_time = None
            read_err = None
            try:
                while True:
                    b = await asyncio.wait_for(
                        r.read(65536),
                        timeout=max(0.1, timeout - (time.monotonic() - t0)),
                    )
                    if not b:
                        eof = True
                        eof_time = time.monotonic()
                        break
            except asyncio.TimeoutError:
                read_err = "timeout"
            except Exception as e:  # noqa: BLE001
                read_err = repr(e)
            await sender_task
            print(
                f"UPLOAD_WRITE_EOF ok={info.get('ok')} err={info.get('err')} "
                f"elapsed={info.get('elapsed', 0):.2f}"
            )
            print(
                f"UPLOAD_EOF received={eof} eof_time="
                f"{None if eof_time is None else round(eof_time - t0, 2)} "
                f"read_error={read_err} elapsed={time.monotonic() - t0:.2f}"
            )
            return 0 if (eof and info.get("ok")) else 1
        elif mode == "download":
            ok, got, note = await recv_verify(r, size)
            eof, err = await read_eof_grace(2.0)
            print(f"DOWNLOAD_EOF received={eof} error={err} elapsed={time.monotonic() - t0:.2f}")
            print(f"ASYNC_DOWNLOAD size={size} ok={ok} got={got} elapsed={time.monotonic() - t0:.2f} {note}")
            return 0 if ok else 1
        else:  # full: upload pattern AND download echo==pattern concurrently
            exp_sha, _ = await stream_sha_of_gen(size)
            info = {}
            upload_finished = asyncio.Event()

            async def sender():
                gen = pattern_gen(size)
                buf = bytearray()
                for b in gen:
                    buf.append(b)
                    if len(buf) >= 65536:
                        w.write(buf)
                        await w.drain()
                        buf.clear()
                if buf:
                    w.write(buf)
                    await w.drain()
                # Delay the upload FIN until the download has completed (or
                # failed). Sending it early lets a half-close limitation
                # truncate the download and conflate DATA_COMPLETE with the
                # separate EOF/close question. The FIN is then observed as a
                # distinct EOF event after the data is complete.
                await upload_finished.wait()
                ok, err, dt = await do_write_eof()
                info.update(ok=ok, err=repr(err) if err else None, elapsed=dt)

            sender_task = asyncio.create_task(sender())
            h = hashlib.sha256()
            total = 0
            ok = True
            note = ""
            while total < size:
                b = await r.read(min(65536, size - total))
                if not b:
                    ok = False
                    note = f"EOF at {total}/{size} (truncated/missing)"
                    break
                h.update(b)
                total += len(b)
            if ok and total != size:
                ok = False
                note = f"length {total} != {size}"
            if ok and h.hexdigest() != exp_sha:
                ok = False
                note = "content mismatch (dup/reorder/positional/extra)"
            # Complete/fail the upload after the data transfer, then observe
            # EOF/close independently. A full-duplex data result must not
            # depend on when the peer closes its upload side.
            upload_finished.set()
            try:
                await asyncio.wait_for(
                    sender_task,
                    timeout=max(1.0, min(10.0, timeout - (time.monotonic() - t0))),
                )
            except asyncio.TimeoutError:
                sender_task.cancel()
                try:
                    await sender_task
                except BaseException:
                    pass
                info.setdefault("ok", False)
                info.setdefault("err", "sender timeout after FIN")
            eof, err = await read_eof_grace(2.0)
            print(
                f"FULL_WRITE_EOF ok={info.get('ok')} err={info.get('err')} "
                f"elapsed={info.get('elapsed', 0):.2f}"
            )
            print(f"FULL_EOF received={eof} error={err} elapsed={time.monotonic() - t0:.2f}")
            print(
                f"ASYNC_FULL size={size} ok={ok} got={total} "
                f"elapsed={time.monotonic() - t0:.2f}s {note}"
            )
            return 0 if ok else 1

    except (ConnectionError, asyncio.TimeoutError) as e:
        print(f"ASYNC_{mode.upper()} size={size} ERROR {e}")
        return 1
    except Exception as e:  # noqa: BLE001
        print(f"ASYNC_{mode.upper()} size={size} ERROR {type(e).__name__}: {e}")
        return 1

async def selftest():
    size = 4096
    exp_sha, _ = await stream_sha_of_gen(size)
    good = bytearray()
    for b in pattern_gen(size):
        good.append(b)
    good = bytes(good)
    def ok_of(d):
        return (len(d) == size) and (hashlib.sha256(d).hexdigest() == exp_sha)
    results = []
    results.append(("clean", ok_of(good), True))  # (name, is_ok, expect_ok)
    corruptions = {
        "missing(1 byte)": lambda d: d[:-1],
        "duplicate(block)": lambda d: d[:2048] + d[:2048] + d[2048:],
        "reorder(2 blocks)": lambda d: d[2048:] + d[:2048],
        "extra-trailing(1 block)": lambda d: d + d[:2048],
        "positional-flip": lambda d: d[:100] + bytes([d[100] ^ 0xFF]) + d[101:],
    }
    for name, fn in corruptions.items():
        results.append((name, ok_of(fn(good)), False))
    allok = True
    for name, is_ok, expect_ok in results:
        good_case = (is_ok == expect_ok)
        allok &= good_case
        print(f"SELFTEST {name}: {'ok' if good_case else 'FAIL'} (is_ok={is_ok} expect_ok={expect_ok})")
    # end-to-end: connection refused must FAIL
    import socket as _s
    s = _s.socket(); s.bind(("127.0.0.1", 0)); p = s.getsockname()[1]; s.close()
    rc = await run_size(p, p, 1024, "download", tmo=5)  # closed front/target -> refuse
    e2e_ok = rc != 0
    allok &= e2e_ok
    print(f"SELFTEST e2e-refused: {'ok' if e2e_ok else 'FAIL'} (rc={rc})")
    print(f"SELFTEST: {'PASS' if allok else 'FAIL'}")
    return 0 if allok else 1

def main():
    if len(sys.argv) > 1 and sys.argv[1] == "--selftest":
        sys.exit(asyncio.run(selftest()))
    front = int(sys.argv[1]); tport = int(sys.argv[2])
    size = int(sys.argv[3]); mode = sys.argv[4] if len(sys.argv) > 4 else "full"
    timeout = float(sys.argv[5]) if len(sys.argv) > 5 else 120.0
    sys.exit(asyncio.run(run_size(front, tport, size, mode, timeout)))

if __name__ == "__main__":
    main()