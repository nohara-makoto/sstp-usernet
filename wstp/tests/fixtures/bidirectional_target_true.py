#!/usr/bin/env python3
"""True independent bidirectional target (R39 P0/P1).

Usage: bidirectional_target_true.py <port> <file_b> <file_a> <size> <result_json>

Per connection, two tasks run concurrently from the start:
  * sender: streams the first SIZE bytes of FILE_B to the client
  * receiver: reads SIZE bytes of FILE_A from the client and validates them
    against FILE_A (streaming SHA-256, per-1MiB progress vs the expected
    prefix SHA, first mismatch offset, last good offset)

There is no send-first/echo behavior: the sender does not wait for the
receiver and the receiver does not wait for the sender.  A's re-echo is not
performed.  The client is expected to send A and receive B concurrently
(fd_async3.py bidir).  Multiple connections are handled by the accept loop;
per-connection results are appended to RESULT_JSON (JSONL).  Errors
(OSError/BrokenPipe/ConnectionReset) include errno/time/cumulative bytes and
are not swallowed.  EOF/data are logged separately.

The old send-first/echo target is preserved as
bidirectional_target_sendfirst.py / the fullab stress path; this file is the
true independent bidirectional target.
"""
import asyncio
import hashlib
import json
import os
import sys
import time

PROGRESS = 1024 * 1024
CHUNK = 256 * 1024


def prefix_sha(path, size):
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


def prefix_progress(path, size, step=PROGRESS):
    prog = {}
    h = hashlib.sha256()
    remaining = size
    pos = 0
    with open(path, "rb") as f:
        while remaining > 0:
            b = f.read(min(step, remaining))
            if not b:
                break
            h.update(b)
            pos += len(b)
            remaining -= len(b)
            if pos % step == 0:
                prog[pos // step] = h.hexdigest()
    return prog


class Result:
    def __init__(self, path):
        self.f = open(path, "a")

    def ev(self, conn, name, **fields):
        rec = {"ev": name, "conn": conn, "mono": round(time.monotonic(), 6),
               "wall_us": time.time() * 1_000_000}
        rec.update(fields)
        self.f.write(json.dumps(rec, separators=(",", ":")) + "\n")
        self.f.flush()


async def send_b(reader_writer, file_b, size, conn, res, expected_sha, expected_prog):
    w = reader_writer[1]
    sent = 0
    h = hashlib.sha256()
    last_mib = -1
    t0 = time.monotonic()
    rate = float(os.environ.get("FD_RATE_MIB_B",
                               os.environ.get("FD_RATE_MIB", "0")) or 0) * 1024 * 1024
    chunk = 16 * 1024 if rate > 0 else CHUNK
    res.ev(conn, "send_start", file=os.path.basename(file_b), bytes=size,
           rate_mib_s=(rate / 1024 / 1024) if rate else 0)
    with open(file_b, "rb") as f:
        while sent < size:
            buf = f.read(min(chunk, size - sent))
            if not buf:
                break
            w.write(buf)
            await w.drain()
            sent += len(buf)
            h.update(buf)
            if rate > 0:
                # Independent download-direction pacing from this task's start.
                target = t0 + sent / rate
                now = time.monotonic()
                if now < target:
                    await asyncio.sleep(target - now)
            mib = sent // PROGRESS
            if mib != last_mib:
                last_mib = mib
                res.ev(conn, "send_mib", mib=mib, bytes=sent,
                      sha256=h.hexdigest(), expected_sha256=expected_sha,
                      elapsed_ms=round((time.monotonic() - t0) * 1000, 3))
    try:
        await w.drain()
    except OSError:
        pass
    res.ev(conn, "send_end", bytes=sent, sha256=h.hexdigest(),
          expected_sha256=expected_sha, match=(sent == size and h.hexdigest() == expected_sha),
          elapsed_ms=round((time.monotonic() - t0) * 1000, 3),
          wall_us=time.time() * 1_000_000)
    return {"bytes": sent, "sha256": h.hexdigest(),
            "expected_sha256": expected_sha,
            "match": sent == size and h.hexdigest() == expected_sha}


async def recv_a(reader_writer, file_a, size, conn, res, expected_sha, expected_prog):
    r = reader_writer[0]
    got = 0
    h = hashlib.sha256()
    first_mismatch = None
    last_good = 0
    next_mib = 0
    eof = False
    err = None
    t0 = time.monotonic()
    res.ev(conn, "recv_start", file=os.path.basename(file_a), bytes=size)
    with open(file_a, "rb") as ef:
        while got < size:
            try:
                b = await r.read(min(CHUNK, size - got))
            except OSError as e:
                err = f"{type(e).__name__}: {e} (errno={getattr(e, 'errno', None)})"
                break
            if not b:
                eof = True
                break
            exp = ef.read(len(b))
            if first_mismatch is None and exp != b:
                for i in range(min(len(b), len(exp))):
                    if b[i] != exp[i]:
                        first_mismatch = got + i
                        break
                if first_mismatch is None and len(b) != len(exp):
                    first_mismatch = got + min(len(b), len(exp))
            h.update(b)
            got += len(b)
            mib = got // PROGRESS
            if mib >= next_mib and got > 0:
                while next_mib <= mib:
                    cum = h.hexdigest()
                    exp_sha = expected_prog.get(next_mib)
                    good = (cum == exp_sha and first_mismatch is None)
                    if good:
                        last_good = got
                    res.ev(conn, "recv_mib", mib=next_mib, bytes=got,
                          sha256=cum, expected_sha256=exp_sha, match=good,
                          first_mismatch=first_mismatch, last_good=last_good,
                          elapsed_ms=round((time.monotonic() - t0) * 1000, 3))
                    next_mib += 1
    res.ev(conn, "recv_end", bytes=got, eof=eof, error=err,
          sha256=h.hexdigest(), expected_sha256=expected_sha,
          match=(got == size and h.hexdigest() == expected_sha
                 and first_mismatch is None),
          first_mismatch=first_mismatch, last_good=last_good,
          elapsed_ms=round((time.monotonic() - t0) * 1000, 3),
          wall_us=time.time() * 1_000_000)
    return {"got": got, "eof": eof, "error": err, "sha256": h.hexdigest(),
            "expected_sha256": expected_sha, "first_mismatch": first_mismatch,
            "last_good": last_good}


async def handle_conn(reader, writer, conn_id, file_b, file_a, size, res,
                     expected_b_sha, expected_b_prog, expected_a_sha, expected_a_prog):
    t0 = time.monotonic()
    res.ev(conn_id, "conn_start", size=size)
    sender = asyncio.create_task(
        send_b((reader, writer), file_b, size, conn_id, res,
               expected_b_sha, expected_b_prog))
    receiver = asyncio.create_task(
        recv_a((reader, writer), file_a, size, conn_id, res,
               expected_a_sha, expected_a_prog))
    # Both tasks are created and run concurrently; gather does not order them.
    send_res, recv_res = await asyncio.gather(sender, receiver)
    # Give the peer a brief chance to observe EOF/close, but keep EOF and data
    # independent: the data results above are complete before this.
    try:
        writer.write_eof()
    except (OSError, RuntimeError):
        pass
    try:
        await writer.drain()
    except OSError:
        pass
    try:
        writer.close()
        await writer.wait_closed()
    except (OSError, RuntimeError):
        pass
    res.ev(conn_id, "conn_end", sent_bytes=send_res.get("bytes"),
          sent_sha256=send_res.get("sha256"), recv_bytes=recv_res["got"],
          recv_sha256=recv_res["sha256"], recv_eof=recv_res["eof"],
          recv_error=recv_res["error"], first_mismatch=recv_res["first_mismatch"],
          last_good=recv_res["last_good"],
          overlap_ms=round((time.monotonic() - t0) * 1000, 3),
          wall_us=time.time() * 1_000_000)


async def main():
    port = int(sys.argv[1])
    file_b = sys.argv[2]
    file_a = sys.argv[3]
    size = int(sys.argv[4])
    result_path = sys.argv[5]
    res = Result(result_path)
    expected_b_sha = prefix_sha(file_b, size)
    expected_a_sha = prefix_sha(file_a, size)
    expected_b_prog = prefix_progress(file_b, size)
    expected_a_prog = prefix_progress(file_a, size)
    res.ev(0, "manifest_expected", size=size,
          file_b_sha=expected_b_sha, file_a_sha=expected_a_sha,
          file_b_progress=len(expected_b_prog), file_a_progress=len(expected_a_prog))

    state = {"conn_id": 0}

    async def client_handler(reader, writer):
        # Per-connection id; the accept loop handles multiple connections.
        state["conn_id"] += 1
        cid = state["conn_id"]
        try:
            await handle_conn(reader, writer, cid, file_b, file_a, size, res,
                              expected_b_sha, expected_b_prog,
                              expected_a_sha, expected_a_prog)
        except Exception as e:  # noqa: BLE001 - record and keep the server up
            res.ev(cid, "conn_fatal", error=repr(e),
                  errno=getattr(e, "errno", None),
                  wall_us=time.time() * 1_000_000)
            try:
                writer.close()
            except Exception:
                pass

    server = await asyncio.start_server(client_handler, "127.0.0.1", port)
    print(f"bidirectional true target listening on {port} size={size}", flush=True)
    async with server:
        await server.serve_forever()


if __name__ == "__main__":
    try:
        asyncio.run(main())
    except OSError as e:
        print(f"bidirectional target fatal: {e}", flush=True)
        sys.exit(1)