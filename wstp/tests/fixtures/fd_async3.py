#!/usr/bin/env python3
"""Improved file-based transfer client (R39 P0-P6).

Reads pre-generated payload-a.bin/payload-b.bin from PAYLOAD_DIR (or
--payload-dir), verifies the requested prefix against
payload-manifest.json, and transfers with bounded chunks.  It never regenerates
the expected payload or its hash after the SOCKS5 connection is established.

Features:
  * send/receive loops call await asyncio.sleep(0) explicitly so the peer
    task gets the event loop (no sender starvation / slow-receiver artifact).
  * bounded chunk reads (default 256 KiB) and a streaming SHA-256; no full
    payload in memory.
  * per-1MiB progress: cumulative bytes, cumulative SHA-256, manifest expected
    SHA, match, elapsed, first mismatch offset, last good offset.
  * optional parallel comparison against the expected file to locate the first
    differing byte on mismatch.
  * timings (JSONL, mono + wall Unix micros) for correlation with the WSTP
    front's WSTP_MEASURE in_tx stalls and the event loop max gap.
  * modes: upload, download, full (echo A), full-ab (send A / receive B,
    independent bidirectional), and --direct TCP (no SOCKS5).
  * full/full-ab delay the upload FIN until the data transfer completes (or
    fails), so DATA_COMPLETE and EOF/close are judged independently.

Usage:
  fd_async3.py <front_or_target_port> <target_port> <size> <mode> \
      <timeout_sec> <payload_dir> <timing_json> [--direct]

The manifest/payloads are shared; the harness generates them once and reuses
them.  This script does not modify the product or the payloads.
"""
import asyncio
import hashlib
import json
import os
import sys
import time
from pathlib import Path

CHUNK = int(os.environ.get("FD_CHUNK", 256 * 1024))
PROGRESS = 1024 * 1024


class Timing:
    def __init__(self, path):
        self.f = open(path, "a") if path else None
        self.t0 = time.monotonic()
        self.ticks = []

    def ev(self, name, **fields):
        if not self.f:
            return
        rec = {
            "ev": name,
            "mono": round(time.monotonic() - self.t0, 6),
            "wall_us": time.time() * 1_000_000,
        }
        rec.update(fields)
        self.f.write(json.dumps(rec, separators=(",", ":")) + "\n")
        self.f.flush()

    def tick(self):
        self.ticks.append(time.monotonic())
        self.ev("loop_tick")

    def finish(self, **fields):
        if self.ticks:
            gaps = [(b - a) * 1000 for a, b in zip(self.ticks, self.ticks[1:])]
            self.ev("loop_max_gap",
                    max_gap_ms=round(max(gaps), 3) if gaps else 0.0,
                    ticks=len(self.ticks), **fields)
        else:
            self.ev("loop_max_gap", max_gap_ms=None, ticks=0, **fields)
        if self.f:
            self.f.close()
            self.f = None


def load_manifest(payload_dir):
    path = Path(payload_dir) / "payload-manifest.json"
    m = json.loads(path.read_text())
    return m


def file_prefix_sha(path, size):
    h = hashlib.sha256()
    remaining = size
    with open(path, "rb") as f:
        while remaining > 0:
            b = f.read(min(1024 * 1024, remaining))
            if not b:
                break
            h.update(b)
            remaining -= len(b)
    return h.hexdigest()


def verify_payload(m, payload_dir, key, size):
    info = m["files"][key]
    p = Path(payload_dir) / info["path"]
    if not p.exists() or p.stat().st_size != info["size"]:
        return False, f"{p}: missing/size mismatch"
    prefix = info.get("prefix_sha256", {}).get(str(size))
    if prefix is None:
        return False, f"{p}: no manifest SHA for size {size}"
    got = file_prefix_sha(p, size)
    if got != prefix:
        return False, f"{p}: prefix SHA mismatch for {size}"
    return True, f"{p}: prefix SHA OK"


async def send_file(w, path, size, timing, label, stats):
    rate = float(os.environ.get("FD_RATE_MIB_A",
                               os.environ.get("FD_RATE_MIB", "0")) or 0) * 1024 * 1024
    sent = 0
    next_mib = 0
    h = hashlib.sha256()
    last = time.monotonic()
    max_gap = 0.0
    t0 = time.monotonic()
    chunk = 16 * 1024 if rate > 0 else CHUNK
    timing.ev(f"{label}_sender_start", file=os.path.basename(path), bytes=size)
    with open(path, "rb") as f:
        while sent < size:
            t_read0 = time.monotonic()
            buf = f.read(min(chunk, size - sent))
            t_read = time.monotonic() - t_read0
            if not buf:
                break
            t_write0 = time.monotonic()
            w.write(buf)
            await w.drain()
            t_drain = time.monotonic() - t_write0
            gap = t_read + t_drain
            if gap > max_gap:
                max_gap = gap
            sent += len(buf)
            h.update(buf)
            if rate > 0:
                # Sustained sender rate so long runs cross the 300s/660s
                # boundaries without regenerating payloads.
                target = t0 + sent / rate
                now = time.monotonic()
                if now < target:
                    await asyncio.sleep(target - now)
            mib = sent // PROGRESS
            if mib >= next_mib and sent > 0:
                while next_mib <= mib:
                    timing.ev(
                        f"{label}_send_mib",
                        mib=next_mib,
                        bytes=sent,
                        sha256=h.hexdigest(),
                        elapsed_ms=round((time.monotonic() - t0) * 1000, 3),
                        file_read_ms=round(t_read * 1000, 3),
                        drain_ms=round(t_drain * 1000, 3),
                        max_chunk_gap_ms=round(max_gap * 1000, 3),
                        wall_us=time.time() * 1_000_000,
                    )
                    next_mib += 1
            await asyncio.sleep(0)
    timing.ev(f"{label}_sender_end", bytes=sent, sha256=h.hexdigest(),
              elapsed_ms=round((time.monotonic() - t0) * 1000, 3),
              max_chunk_gap_ms=round(max_gap * 1000, 3),
              received=stats["received"],
              wall_us=time.time() * 1_000_000)
    return sent, h.hexdigest()


async def recv_verify(r, path, size, expected_sha, progress, timing, label, stats):
    h = hashlib.sha256()
    total = 0
    first_mismatch = None
    last_good = 0
    next_mib = 0
    eof = False
    read_err = None
    t0 = time.monotonic()
    timing.ev(f"{label}_receiver_start", file=os.path.basename(path), bytes=size)
    with open(path, "rb") as ef:
        while total < size:
            t_read0 = time.monotonic()
            b = await r.read(min(CHUNK, size - total))
            t_read = time.monotonic() - t_read0
            if not b:
                eof = True
                break
            exp = ef.read(len(b))
            if first_mismatch is None and exp != b:
                # Locate the first differing byte in this chunk.
                for i in range(min(len(b), len(exp))):
                    if b[i] != exp[i]:
                        first_mismatch = total + i
                        break
                if first_mismatch is None and len(b) != len(exp):
                    first_mismatch = total + min(len(b), len(exp))
            h.update(b)
            total += len(b)
            stats["received"] = total
            mib = total // PROGRESS
            if mib >= next_mib and total > 0:
                while next_mib <= mib:
                    cum = h.hexdigest()
                    exp_sha = progress.get(str(next_mib))
                    good = (cum == exp_sha and first_mismatch is None)
                    if good:
                        last_good = total
                    timing.ev(
                        f"{label}_recv_mib",
                        mib=next_mib,
                        bytes=total,
                        sha256=cum,
                        expected_sha256=exp_sha,
                        match=good,
                        first_mismatch=first_mismatch,
                        last_good=last_good,
                        elapsed_ms=round((time.monotonic() - t0) * 1000, 3),
                        read_ms=round(t_read * 1000, 3),
                        wall_us=time.time() * 1_000_000,
                    )
                    next_mib += 1
            await asyncio.sleep(0)
    if not eof and read_err is None and total < size:
        read_err = f"EOF at {total}/{size}"
    timing.ev(f"{label}_receiver_end", bytes=total, eof=eof, read_error=read_err,
              sha256=h.hexdigest(), expected_sha256=expected_sha,
              match=(total == size and h.hexdigest() == expected_sha
                     and first_mismatch is None),
              first_mismatch=first_mismatch, last_good=last_good,
              elapsed_ms=round((time.monotonic() - t0) * 1000, 3),
              wall_us=time.time() * 1_000_000)
    return {
        "ok": total == size and h.hexdigest() == expected_sha
              and first_mismatch is None,
        "got": total,
        "sha256": h.hexdigest(),
        "expected_sha256": expected_sha,
        "first_mismatch": first_mismatch,
        "last_good": last_good,
        "eof": eof,
        "read_error": read_err,
    }


async def read_eof_grace(r, seconds, timing, label):
    try:
        while True:
            b = await asyncio.wait_for(r.read(65536), timeout=seconds)
            if not b:
                timing.ev(f"{label}_eof", wall_us=time.time() * 1_000_000)
                return True, None
    except asyncio.TimeoutError:
        timing.ev(f"{label}_eof_timeout", wall_us=time.time() * 1_000_000)
        return False, "timeout"
    except Exception as e:  # noqa: BLE001
        timing.ev(f"{label}_eof_error", error=repr(e),
                  wall_us=time.time() * 1_000_000)
        return False, repr(e)


async def run_size(front, target, size, mode, timeout, payload_dir, timing_path,
                  direct=False):
    t0 = time.monotonic()
    timing = Timing(timing_path)
    stats = {"received": 0}
    stop_hb = asyncio.Event()

    async def heartbeat():
        while not stop_hb.is_set():
            timing.tick()
            await asyncio.sleep(0.1)

    hb = asyncio.create_task(heartbeat())
    m = load_manifest(payload_dir)
    ok_a, why_a = verify_payload(m, payload_dir, "a", size)
    ok_b, why_b = verify_payload(m, payload_dir, "b", size)
    if not (ok_a and ok_b):
        print(f"PAYLOAD_VERIFY FAIL a={why_a} b={why_b}")
        return 2
    progress_a = {int(k): v for k, v in m["files"]["a"]["progress_sha256"].items()}
    progress_b = {int(k): v for k, v in m["files"]["b"]["progress_sha256"].items()}
    sha_a = m["files"]["a"]["prefix_sha256"][str(size)]
    sha_b = m["files"]["b"]["prefix_sha256"][str(size)]
    path_a = str(Path(payload_dir) / m["files"]["a"]["path"])
    path_b = str(Path(payload_dir) / m["files"]["b"]["path"])
    timing.ev("run_start", mode=mode, size=size, direct=direct,
              payload_dir=payload_dir, sha_a=sha_a, sha_b=sha_b)

    async def do_write_eof():
        t = time.monotonic()
        try:
            w.write_eof()
            try:
                await w.drain()
            except Exception:
                pass
            return True, None, time.monotonic() - t
        except BaseException as e:  # noqa: BLE001
            return False, e, time.monotonic() - t

    try:
        timing.ev("connect_start")
        if direct:
            r, w = await asyncio.wait_for(
                asyncio.open_connection("127.0.0.1", target), timeout)
        else:
            r, w = await asyncio.wait_for(
                socks5_connect(front, target), timeout)
        timing.ev("connect_ok")
        print("STAGE tcp_socks5_ok")
        info = {}
        upload_finished = asyncio.Event()

        async def sender_a():
            sent, sha = await send_file(
                w, path_a, size, timing, "ab" if mode == "full-ab" else "full",
                stats)
            info["sent"] = sent
            info["sent_sha"] = sha
            await upload_finished.wait()
            ok, err, dt = await do_write_eof()
            info.update(write_eof_ok=ok, write_eof_err=repr(err) if err else None,
                        write_eof_elapsed=dt)
            timing.ev("full_write_eof", ok=ok, err=repr(err) if err else None,
                      elapsed=dt, wall_us=time.time() * 1_000_000)

        if mode == "full":
            # Echo full: send A, receive the echoed A.
            async def receiver():
                res = await recv_verify(
                    r, path_a, size, sha_a, progress_a, timing, "full", stats)
                info.update(rcv=res)
                return res
        else:
            # Independent bidirectional full: send A, receive B, then the
            # echoed A.  Both directions are verified; the sender waits for
            # this receiver completion before its FIN.
            async def receiver():
                res_b = await recv_verify(
                    r, path_b, size, sha_b, progress_b, timing, "ab_b", stats)
                res_a = await recv_verify(
                    r, path_a, size, sha_a, progress_a, timing, "ab_a", stats)
                res = {
                    "ok": res_b["ok"] and res_a["ok"],
                    "got": res_b["got"],
                    "got_a": res_a["got"],
                    "sha256": res_b["sha256"],
                    "expected_sha256": sha_b,
                    "first_mismatch": (res_b["first_mismatch"]
                                      if res_b["first_mismatch"] is not None
                                      else res_a["first_mismatch"]),
                    "last_good": min(res_b["last_good"], res_a["last_good"]),
                    "eof": res_b["eof"] and res_a["eof"],
                    "read_error": res_b["read_error"] or res_a["read_error"],
                }
                info["rcv_b"] = res_b
                info["rcv_a"] = res_a
                info.update(rcv=res)
                return res

        if mode == "upload":
            await send_file(w, path_a, size, timing, "up", stats)
            ok, err, dt = await do_write_eof()
            info.update(write_eof_ok=ok, write_eof_err=repr(err) if err else None,
                        write_eof_elapsed=dt)
            timing.ev("full_write_eof", ok=ok, err=repr(err) if err else None,
                      elapsed=dt, wall_us=time.time() * 1_000_000)
            eof, eerr = await read_eof_grace(r, min(10.0, timeout), timing, "up")
            print(f"UPLOAD_WRITE_EOF ok={info.get('write_eof_ok')} "
                  f"err={info.get('write_eof_err')} elapsed={info.get('write_eof_elapsed',0):.2f}")
            print(f"UPLOAD_EOF received={eof} error={eerr} "
                  f"elapsed={time.monotonic()-t0:.2f}")
            print(f"UPLOAD_SENT bytes={info.get('sent')} sha256={info.get('sent_sha')} "
                  f"expected={sha_a}")
            return 0 if (eof and info.get("write_eof_ok")) else 1

        if mode == "download":
            res = await recv_verify(r, path_b, size, sha_b, progress_b,
                                   timing, "dl", stats)
            eof, eerr = await read_eof_grace(r, 2.0, timing, "dl")
            print(f"DOWNLOAD_DATA_EOF received={res['eof']} "
                  f"error={res['read_error'] or 'ok'} "
                  f"elapsed={time.monotonic()-t0:.2f} (data-complete EOF)")
            print(f"DOWNLOAD_EOF received={eof} error={eerr} "
                  f"elapsed={time.monotonic()-t0:.2f} (post-grace final EOF)")
            print(f"ASYNC_DOWNLOAD size={size} ok={res['ok']} got={res['got']} "
                  f"elapsed={time.monotonic()-t0:.2f} "
                  f"first_mismatch={res['first_mismatch']} last_good={res['last_good']} "
                  f"eof={res['eof']} {res['read_error'] or 'ok'} (data-complete eof)")
            return 0 if res["ok"] else 1

        if mode == "bidir":
            # True independent bidirectional: sender A and receiver B start
            # concurrently (no send-first, no A echo).  The sender half-closes
            # after A is sent while B is still being received; the target
            # validates A and sends B.  B data and EOF are judged separately.
            async def sender_bidir():
                sent, sha = await send_file(w, path_a, size, timing, "bidir_a", stats)
                info["sent"] = sent
                info["sent_sha"] = sha
                if os.environ.get("FD_NO_HALFCLOSE") == "1":
                    # Keep the upload direction open until the peer closes, so
                    # the test does not depend on WSTP half-close propagation.
                    # Both directions are still concurrent from the start.
                    info["write_eof_ok"] = None
                    info["write_eof_err"] = "skipped (FD_NO_HALFCLOSE)"
                    timing.ev("bidir_skip_write_eof", reason="FD_NO_HALFCLOSE",
                              wall_us=time.time() * 1_000_000)
                else:
                    ok, err, dt = await do_write_eof()
                    info.update(write_eof_ok=ok, write_eof_err=repr(err) if err else None,
                                write_eof_elapsed=dt)
                    timing.ev("bidir_write_eof", ok=ok, err=repr(err) if err else None,
                              elapsed=dt, wall_us=time.time() * 1_000_000)

            async def receiver_bidir():
                rp = float(os.environ.get("READ_PAUSE", "0") or 0)
                if rp > 0:
                    timing.ev("bidir_read_pause_begin", seconds=rp)
                    await asyncio.sleep(rp)
                    timing.ev("bidir_read_pause_end")
                res = await recv_verify(
                    r, path_b, size, sha_b, progress_b, timing, "bidir_b", stats)
                info["rcv"] = res
                return res

            sender_task = asyncio.create_task(sender_bidir())
            receiver_task = asyncio.create_task(receiver_bidir())
            rcv = await receiver_task
            try:
                await asyncio.wait_for(
                    sender_task,
                    timeout=max(1.0, min(15.0, timeout - (time.monotonic() - t0))),
                )
            except asyncio.TimeoutError:
                sender_task.cancel()
                try:
                    await sender_task
                except BaseException:
                    pass
                info["write_eof_ok"] = False
                info["write_eof_err"] = "sender timeout"
            if mode == "hold":
                # P5-B peer-not-close fixture: complete the transfer, half-close
                # the write (app TCP EOF), keep the connection/open reverse and
                # do not close for HOLD_SEC so the peer (front) does not close
                # the Yamux connection.  Observation-only, harness side.
                hold = float(os.environ.get("HOLD_SEC", "30"))
                timing.ev("hold_begin", seconds=hold)
                await asyncio.sleep(hold)
                timing.ev("hold_end")
                eof, eerr = False, "held (no close)"
            else:
                eof, eerr = await read_eof_grace(r, 2.0, timing, "bidir")
            print(f"BIDIR_WRITE_EOF ok={info.get('write_eof_ok')} "
                  f"err={info.get('write_eof_err')} "
                  f"elapsed={info.get('write_eof_elapsed',0):.2f}")
            print(f"BIDIR_EOF received={eof} error={eerr} "
                  f"elapsed={time.monotonic()-t0:.2f}")
            print(f"BIDIR_SENT bytes={info.get('sent')} sha256={info.get('sent_sha')} "
                  f"expected={sha_a}")
            print(f"ASYNC_BIDIR size={size} ok={rcv['ok']} got={rcv['got']} "
                  f"sha256={rcv['sha256']} expected_sha256={sha_b} "
                  f"first_mismatch={rcv['first_mismatch']} last_good={rcv['last_good']} "
                  f"eof={rcv['eof']} sent_a_bytes={info.get('sent')} "
                  f"sent_a_sha256={info.get('sent_sha')} "
                  f"elapsed={time.monotonic()-t0:.2f}s {rcv['read_error'] or 'ok'}")
            return 0 if rcv["ok"] else 1

        # full / full-ab: sender A and receiver B concurrently.
        sender_task = asyncio.create_task(sender_a())
        receiver_task = asyncio.create_task(receiver())
        rcv = await receiver_task
        # Delay the upload FIN until the download/data transfer completes (or
        # fails), so DATA_COMPLETE is separated from EOF/close.
        upload_finished.set()
        try:
            await asyncio.wait_for(
                sender_task,
                timeout=max(1.0, min(15.0, timeout - (time.monotonic() - t0))),
            )
        except asyncio.TimeoutError:
            sender_task.cancel()
            try:
                await sender_task
            except BaseException:
                pass
            info["write_eof_ok"] = False
            info["write_eof_err"] = "sender timeout after FIN"
        eof, eerr = await read_eof_grace(r, 2.0, timing, "full")
        label = "FULL_AB" if mode == "full-ab" else "FULL"
        print(f"{label}_WRITE_EOF ok={info.get('write_eof_ok')} "
              f"err={info.get('write_eof_err')} "
              f"elapsed={info.get('write_eof_elapsed',0):.2f}")
        print(f"{label}_EOF received={eof} error={eerr} "
              f"elapsed={time.monotonic()-t0:.2f}")
        print(f"{label}_SENT bytes={info.get('sent')} sha256={info.get('sent_sha')} "
              f"expected={sha_a}")
        extra = ""
        if mode == "full-ab":
            ra = info.get("rcv_a", {})
            extra = (f" got_a={ra.get('got')} sha_a={ra.get('sha256')} "
                     f"expected_a={sha_a} first_mismatch_a={ra.get('first_mismatch')}")
        print(f"ASYNC_{label} size={size} ok={rcv['ok']} got={rcv['got']}{extra} "
              f"elapsed={time.monotonic()-t0:.2f}s "
              f"first_mismatch={rcv['first_mismatch']} last_good={rcv['last_good']} "
              f"eof={rcv['eof']} {rcv['read_error'] or 'ok'}")
        return 0 if rcv["ok"] else 1

    except (ConnectionError, asyncio.TimeoutError) as e:
        print(f"ASYNC_{mode.upper()} size={size} ERROR {e}")
        return 1
    except Exception as e:  # noqa: BLE001
        print(f"ASYNC_{mode.upper()} size={size} ERROR {type(e).__name__}: {e}")
        return 1
    finally:
        stop_hb.set()
        hb.cancel()
        timing.finish(mode=mode, size=size, received=stats["received"],
                    max_recv_gap_ms=None)


async def socks5_connect(front, tport):
    r, w = await asyncio.open_connection("127.0.0.1", front)
    w.write(b"\x05\x01\x00"); await w.drain()
    if await r.readexactly(2) != b"\x05\x00":
        raise ConnectionError("socks5 greeting/reply failed")
    import socket as _s
    ipb = _s.inet_aton("127.0.0.1")
    w.write(b"\x05\x01\x00\x01" + ipb + tport.to_bytes(2, "big")); await w.drain()
    if (await r.readexactly(10))[1] != 0:
        raise ConnectionError("socks5 connect failed")
    # Test-only knob: let the paused test client's kernel buffer absorb a
    # transfer so the server-side relay can finish while the client is not
    # reading.  Without it the small default receive window applies backpressure
    # and the relay does not end early, which hides the forced-close path.
    rcv = int(os.environ.get("R39_RCVBUF", "0") or 0)
    if rcv:
        sock = w.get_extra_info("socket")
        if sock is not None:
            sock.setsockopt(_s.SOL_SOCKET, _s.SO_RCVBUF, rcv)
    return r, w


def main():
    if len(sys.argv) < 8:
        print(__doc__)
        return 2
    front = int(sys.argv[1])
    target = int(sys.argv[2])
    size = int(sys.argv[3])
    mode = sys.argv[4]
    timeout = float(sys.argv[5])
    payload_dir = sys.argv[6]
    timing_path = sys.argv[7]
    direct = "--direct" in sys.argv[8:]
    if mode not in ("upload", "download", "full", "full-ab", "bidir", "hold"):
        print(f"unknown mode {mode}")
        return 2
    sys.exit(asyncio.run(run_size(front, target, size, mode, timeout,
                                payload_dir, timing_path, direct)))


if __name__ == "__main__":
    sys.exit(main())