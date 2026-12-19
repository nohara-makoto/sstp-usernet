"""Server/client entry points for the isolated R26 P4 credit PoC.

Experimental only. Not linked into the product binaries and not enabled by
any product CLI. Loopback/test credentials only; no production wire change.
"""

import argparse
import asyncio
import hashlib
import json
import os
import random
import sys
import time

from . import connection as C
from . import protocol as P


def deterministic_chunk(seed, offset, n):
    rng = random.Random((seed ^ (offset * 0x9E3779B1)) & 0xFFFFFFFF)
    return rng.randbytes(n)


def settings_payload(args, nonce):
    return P.pack_settings(
        args.version, args.caps, args.window, args.window, args.window,
        args.max_frame, args.queue, args.session_budget, args.global_budget,
        nonce,
    )


def validate_settings(my, peer, role):
    if peer["versions"] != P.PROTOCOL_VERSION:
        raise RuntimeError(f"{role}: unsupported peer protocol version {peer['versions']}")
    if not (peer["caps"] & P.CAP_CREDIT and peer["caps"] & P.CAP_FIN and peer["caps"] & P.CAP_RESET):
        raise RuntimeError(f"{role}: peer missing required capabilities")
    if peer["max_frame"] > my["max_frame"]:
        raise RuntimeError(f"{role}: peer max_frame too large")
    if peer["init_c2s"] > peer["max_window"] or peer["init_s2c"] > peer["max_window"]:
        raise RuntimeError(f"{role}: initial window exceeds max")
    if peer["queue_elements"] == 0 or peer["session_budget"] == 0:
        raise RuntimeError(f"{role}: invalid budget/queue settings")
    return {
        "versions": P.PROTOCOL_VERSION,
        "caps": peer["caps"],
        "init_c2s": min(my["init_c2s"], peer["init_c2s"]),
        "init_s2c": min(my["init_s2c"], peer["init_s2c"]),
        "max_window": min(my["max_window"], peer["max_window"]),
        "max_frame": min(my["max_frame"], peer["max_frame"]),
        "queue_elements": min(my["queue_elements"], peer["queue_elements"]),
        "session_budget": min(my["session_budget"], peer["session_budget"]),
        "global_budget": min(my["global_budget"], peer["global_budget"]),
        "nonce": peer["nonce"],
    }


async def handshake(link, role, args, nonce):
    await link.send_message(P.T_SETTINGS, settings_payload(args, nonce))
    mtype, payload = await link.recv_message()
    if mtype != P.T_SETTINGS:
        raise RuntimeError(f"{role}: expected SETTINGS, got type {mtype}")
    peer = P.unpack_settings(payload)
    my = P.unpack_settings(settings_payload(args, nonce))
    return validate_settings(my, peer, role)


async def run_echo_server(conn, args):
    # Decoupled echo: the reader always reads/grants client credits; a writer
    # sends echoes with server credits. This avoids a read/echo send deadlock
    # when the send side blocks, and a sentinel lets the writer half-close
    # after draining. The echo queue is bounded; a slow echo consumer applies
    # backpressure by filling it (reader stops reading/grants).
    # The echo queue must be able to hold at least the sender's outbound credit
    # window: otherwise the reader blocks filling the queue before granting the
    # peer credits, and both directions can deadlock (R28 P1 circular
    # backpressure). Memory stays bounded by the credit window, not the total
    # transfer size.
    # asyncio.Queue maxsize is a count, not bytes; size it so the echo queue
    # is bounded by roughly the send window in bytes (chunks are ~args.chunk).
    q = asyncio.Queue(maxsize=max(1, args.window // max(1, args.chunk)))

    async def reader():
        if os.environ.get("R26_POC_DEBUG"):
            print(f"[srv] echo reader START fin_in={conn.fin_in} q={conn.recv_q.qsize()} ovf={len(conn.overflow)} recv={conn.received_total} rel={conn.local_released}", file=sys.stderr, flush=True)
        while True:
            data = await conn.read()
            if os.environ.get("R26_POC_DEBUG"):
                print(f"[srv] echo reader read returned {None if data is None else len(data)} rel={conn.local_released}", file=sys.stderr, flush=True)
            if data is None:
                break
            if os.environ.get("R26_POC_DEBUG"):
                print(f"[srv] echo reader got {len(data)} qsize_before={q.qsize()}", file=sys.stderr, flush=True)
            await q.put(data)
            if os.environ.get("R26_POC_DEBUG"):
                print(f"[srv] echo reader put qsize_after={q.qsize()}", file=sys.stderr, flush=True)
        if os.environ.get("R26_POC_DEBUG"):
            print(f"[srv] echo reader done qsize={q.qsize()}", file=sys.stderr, flush=True)
        await q.put(None)  # drain queued echoes, then the writer half-closes

    async def writer():
        while True:
            if os.environ.get("R26_POC_DEBUG"):
                print(f"[srv] echo writer waiting qsize={q.qsize()}", file=sys.stderr, flush=True)
            item = await q.get()
            if os.environ.get("R26_POC_DEBUG"):
                print(f"[srv] echo writer got item={None if item is None else len(item)} qsize={q.qsize()}", file=sys.stderr, flush=True)
            if item is None:
                break
            if os.environ.get("R26_POC_DEBUG"):
                print(f"[srv] echo writer sending {len(item)} qsize={q.qsize()}", file=sys.stderr, flush=True)
            await conn.send(item)
        if os.environ.get("R26_POC_DEBUG"):
            print("[srv] echo writer eof", file=sys.stderr, flush=True)
        await conn.eof()

    rt = asyncio.create_task(reader())
    wt = asyncio.create_task(writer())
    await rt
    await wt


async def run_eof_upstream_server(conn, args):
    total = 0
    while True:
        data = await conn.read()
        if data is None:
            break
        total += len(data)
    # Respond only after observing the peer's FIN (EOF-dependent upstream).
    await conn.send(f"EOF:{total}".encode())
    await conn.eof()
    return total


async def run_discard_server(conn, args):
    total = 0
    while True:
        data = await conn.read()
        if data is None:
            break
        total += len(data)
        if args.slow_read_ms:
            await asyncio.sleep(args.slow_read_ms / 1000.0)
    await conn.eof()
    return total


async def run_upload_server(conn, args):
    total = 0
    h = hashlib.sha256()
    while True:
        data = await conn.read()
        if data is None:
            break
        total += len(data)
        h.update(data)
        if args.slow_read_ms:
            await asyncio.sleep(args.slow_read_ms / 1000.0)
        if total % (256 * 1024) < len(data):
            print(f"[srv] upload read {total}", file=sys.stderr, flush=True)
    _d = f"DONE {total} {h.hexdigest()}\n".encode()
    if os.environ.get("R26_POC_DEBUG"):
        print(f"[srv] sending DONE len={len(_d)} total={total}", file=sys.stderr, flush=True)
    await conn.send(_d)
    if os.environ.get("R26_POC_DEBUG"):
        print("[srv] DONE queued", file=sys.stderr, flush=True)
    await conn.eof()
    return total


async def run_download_server(conn, args):
    # Deterministic payload; the client verifies the received hash.
    off = 0
    while off < args.size:
        n = min(args.chunk, args.size - off)
        await conn.send(deterministic_chunk(args.seed, off, n))
        off += n
    await conn.eof()
    return args.size


async def serve(args):
    nonce = os.urandom(8)
    nonce_int = int.from_bytes(nonce, "big")

    metrics_path = args.metrics
    metrics = C.Metrics(metrics_path)

    async def client_handler(reader, writer):
        link = C.TCPLink(reader, writer, args.max_frame)
        conn = None
        try:
            settings = await handshake(link, "server", args, nonce_int)
            conn = C.Connection(link, is_client=False, settings=settings,
                                mode=args.mode, metrics=metrics,
                                on_log=lambda m: print(f"[srv] {m}", file=sys.stderr, flush=True))
            await conn.start()
            if args.behavior == "echo":
                await run_echo_server(conn, args)
            elif args.behavior == "eof_upstream":
                await run_eof_upstream_server(conn, args)
            elif args.behavior == "discard":
                await run_discard_server(conn, args)
            elif args.behavior == "upload":
                await run_upload_server(conn, args)
            elif args.behavior == "download":
                await run_download_server(conn, args)
            else:
                raise RuntimeError(f"unknown behavior {args.behavior}")
            await conn.wait_closed()
            # Allow the peer to read final frames before teardown; wait for the
            # peer's TCP close (or a bounded grace) rather than a fixed sleep.
            try:
                await asyncio.wait_for(conn.wait_reader_done(), timeout=5.0)
            except Exception:
                pass
            conn._abort("server_exit", "")
        except Exception as e:
            print(f"[srv] handler error: {type(e).__name__}: {e}", file=sys.stderr, flush=True)
        finally:
            if conn is not None:
                conn._abort("server_exit", "")
            try:
                writer.close()
                await writer.wait_closed()
            except Exception:
                pass
            metrics.update(conn) if conn is not None else None
            await metrics.write()

    server = await asyncio.start_server(client_handler, args.bind, args.port)
    addrs = server.sockets[0].getsockname()
    print(json.dumps({"listening": True, "port": addrs[1], "pid": os.getpid()}), flush=True)
    async with server:
        await server.serve_forever()


async def run_client(args):
    nonce_int = int.from_bytes(os.urandom(8), "big")
    metrics = C.Metrics(args.metrics)
    reader, writer = await asyncio.open_connection(args.bind, args.port)
    link = C.TCPLink(reader, writer, args.max_frame)
    settings = await handshake(link, "client", args, nonce_int)
    conn = C.Connection(link, is_client=True, settings=settings, mode=args.mode,
                        metrics=metrics,
                        on_log=lambda m: print(f"[cli] {m}", file=sys.stderr, flush=True))
    await conn.start()
    result = {"ok": False, "error": None, "sent": 0, "received": 0,
              "sent_sha256": None, "recv_sha256": None, "mode": args.mode,
              "window": args.window, "queue": args.queue, "behavior": args.behavior}
    t0 = time.time()
    try:
        if args.behavior == "echo":
            sent_hash = hashlib.sha256()
            recv_hash = hashlib.sha256()
            sent = 0
            received = 0
            async def sender():
                nonlocal sent
                while sent < args.size:
                    n = min(args.chunk, args.size - sent)
                    data = deterministic_chunk(args.seed, sent, n)
                    sent_hash.update(data)
                    await conn.send(data)
                    sent += n
                # Echo: half-close after sending so the server drains and
                # half-closes its echo; without this the FIN/FIN completion
                # never arrives (R28 harness defect).
                await conn.eof()
            async def receiver():
                nonlocal received
                while True:
                    data = await conn.read()
                    if data is None:
                        break
                    received += len(data)
                    recv_hash.update(data)
            st = asyncio.create_task(sender())
            rt = asyncio.create_task(receiver())
            await st
            await rt
            result.update(sent=sent, received=received,
                         sent_sha256=sent_hash.hexdigest(),
                         recv_sha256=recv_hash.hexdigest(),
                         ok=(sent == args.size and received == args.size
                             and sent_hash.hexdigest() == recv_hash.hexdigest()))
        elif args.behavior == "eof_upstream":
            # Send all, half-close, then read the EOF-dependent response.
            sent = 0
            sha = hashlib.sha256()
            while sent < args.size:
                n = min(args.chunk, args.size - sent)
                data = deterministic_chunk(args.seed, sent, n)
                sha.update(data)
                await conn.send(data)
                sent += n
            await conn.eof()
            resp = await conn.read()
            resp_bytes = resp if resp else b""
            while True:
                data = await conn.read()
                if data is None:
                    break
                resp_bytes += data
            result.update(sent=sent, received=len(resp_bytes),
                         sent_sha256=sha.hexdigest(),
                         recv_sha256=hashlib.sha256(resp_bytes).hexdigest(),
                         response=resp_bytes[:200].decode("utf-8", "replace"),
                         ok=(sent == args.size and resp_bytes.startswith(b"EOF:")),
                         )
        elif args.behavior == "discard":
            sent = 0
            while sent < args.size:
                n = min(args.chunk, args.size - sent)
                data = deterministic_chunk(args.seed, sent, n)
                await conn.send(data)
                sent += n
            if args.eof_after:
                await conn.eof()
            result.update(sent=sent, ok=(sent == args.size))
        elif args.behavior == "upload":
            # Concurrent sender + collector: the sender blocks on credits while
            # the collector keeps draining the reverse direction (and the final
            # DONE response), avoiding a sequential full-duplex stall.
            box = {"sha": hashlib.sha256(), "sent": 0}
            resp = bytearray()

            async def sender():
                while box["sent"] < args.size:
                    n = min(args.chunk, args.size - box["sent"])
                    data = deterministic_chunk(args.seed, box["sent"], n)
                    box["sha"].update(data)
                    await conn.send(data)
                    box["sent"] += n
                await conn.eof()

            async def collector():
                while True:
                    data = await conn.read()
                    if data is None:
                        break
                    resp.extend(data)

            st = asyncio.create_task(sender())
            rt = asyncio.create_task(collector())
            await st
            await rt
            text = resp.decode("utf-8", "replace").strip()
            parts = text.split()
            ok = (len(parts) == 3 and parts[0] == "DONE"
                  and int(parts[1]) == args.size
                  and parts[2] == box["sha"].hexdigest())
            result.update(sent=box["sent"], received=len(resp),
                         sent_sha256=box["sha"].hexdigest(),
                         response=text[:200], ok=ok)
        elif args.behavior == "download":
            got = 0
            h = hashlib.sha256()

            async def reader():
                nonlocal got
                while True:
                    data = await conn.read()
                    if data is None:
                        break
                    got += len(data)
                    h.update(data)

            async def go():
                # Exercise the reverse direction and yield the loop while the
                # main transfer flows; the server ignores this payload.
                await conn.send(b"GO")
                await conn.eof()

            rt = asyncio.create_task(reader())
            gt = asyncio.create_task(go())
            await rt
            await gt
            expected = hashlib.sha256()
            off = 0
            while off < args.size:
                n = min(args.chunk, args.size - off)
                expected.update(deterministic_chunk(args.seed, off, n))
                off += n
            result.update(sent=0, received=got, recv_sha256=h.hexdigest(),
                         expected_sha256=expected.hexdigest(),
                         ok=(got == args.size and h.hexdigest() == expected.hexdigest()))
        else:
            raise RuntimeError(f"unknown client behavior {args.behavior}")
    except Exception as e:
        result["error"] = f"{type(e).__name__}: {e}"
    finally:
        result["elapsed_s"] = round(time.time() - t0, 4)
        if not conn.fin_out:
            try:
                await conn.eof()
            except Exception:
                pass
        try:
            await asyncio.wait_for(conn.wait_closed(), timeout=2.0)
        except Exception:
            pass
        conn._abort("client_exit", "")
        try:
            writer.close()
            await writer.wait_closed()
        except Exception:
            pass
        metrics.update(conn)
        await metrics.write()
        print(json.dumps(result), flush=True)
        return 0 if result["ok"] else 1


def build_parser():
    ap = argparse.ArgumentParser(description="R26 P4 isolated credit PoC (experimental)")
    ap.add_argument("role", choices=["server", "client"])
    ap.add_argument("--bind", default="127.0.0.1")
    ap.add_argument("--port", type=int, required=True)
    ap.add_argument("--mode", choices=["credit", "credit_bounded", "nofire", "nofire_bounded"], default="credit")
    ap.add_argument("--window", type=int, default=262144)
    ap.add_argument("--queue", type=int, default=256)
    ap.add_argument("--max-frame", type=int, default=262144)
    ap.add_argument("--behavior", default="echo",
                    choices=["echo", "eof_upstream", "discard", "upload", "download"])
    ap.add_argument("--size", type=int, default=0)
    ap.add_argument("--chunk", type=int, default=65536)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--eof-after", action="store_true")
    ap.add_argument("--slow-read-ms", type=int, default=0)
    ap.add_argument("--version", type=int, default=P.PROTOCOL_VERSION)
    ap.add_argument("--caps", type=int, default=P.CAP_CREDIT | P.CAP_FIN | P.CAP_RESET)
    ap.add_argument("--session-budget", type=int, default=8 * 1024 * 1024)
    ap.add_argument("--global-budget", type=int, default=64 * 1024 * 1024)
    ap.add_argument("--metrics", required=True)
    return ap


def main():
    args = build_parser().parse_args()
    if args.role == "server":
        asyncio.run(serve(args))
    else:
        raise SystemExit(asyncio.run(run_client(args)))


if __name__ == "__main__":
    main()