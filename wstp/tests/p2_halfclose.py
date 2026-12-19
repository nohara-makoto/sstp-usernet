#!/usr/bin/env python3
"""P2 minimal reproduction: WSTP 10 MiB upload with/without app write EOF.

Starts an echo server, a WSTP relay server, and an independent SOCKS5 or
HTTP CONNECT front (R23/R24 binaries). For each cell, a raw client sends an
HTTP POST with Content-Length N and optionally calls shutdown(SHUT_WR) after
the body, then reads the full echo response and verifies the body hash.

The echo responds after Content-Length (not EOF), so a correct relay must
forward all N bytes regardless of whether the client half-closes the write
side. A front that tears down the tunnel on app EOF will show RECV_SHORT/400
or a truncated response.

Test-only harness; no product runtime change.
"""
import argparse
import hashlib
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


def wait_port(port, proc, logpath, timeout=10.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"process exited early; see {logpath}")
        try:
            s = socket.create_connection(("127.0.0.1", port), timeout=0.2)
            s.close()
            return
        except OSError:
            time.sleep(0.02)
    raise RuntimeError(f"port {port} not ready; see {logpath}")


def recv_exactly(s, n, deadline):
    buf = b""
    while len(buf) < n:
        remaining = deadline - time.time()
        if remaining <= 0:
            raise TimeoutError(f"short read {len(buf)}/{n}")
        s.settimeout(remaining)
        chunk = s.recv(n - len(buf))
        if not chunk:
            raise EOFError(f"eof {len(buf)}/{n}")
        buf += chunk
    return buf


def read_headers(s, deadline):
    buf = b""
    while b"\r\n\r\n" not in buf:
        chunk = s.recv(4096)
        if not chunk:
            raise EOFError("eof in headers")
        buf += chunk
    head, rest = buf.split(b"\r\n\r\n", 1)
    return head, rest


def parse_content_length(head):
    for line in head.split(b"\r\n")[1:]:
        k, _, v = line.partition(b":")
        if k.strip().lower() == b"content-length":
            return int(v.strip())
    return None


def run_client(front_port, echo_port, size, eof, mode, timeout, payload_path,
               send_chunk=0, chunk_delay_ms=0, path="/echo/", slow_read_ms=0,
               cancel_after=0):
    with open(payload_path, "rb") as f:
        body = f.read()
    expected = hashlib.sha256(body).hexdigest()
    s = socket.create_connection(("127.0.0.1", front_port), timeout=timeout)
    s.settimeout(timeout)
    t0 = time.time()
    try:
        if mode == "socks5":
            s.sendall(b"\x05\x01\x00")
            if recv_exactly(s, 2, time.time() + timeout) != b"\x05\x00":
                raise RuntimeError("socks5 auth failed")
            s.sendall(
                b"\x05\x01\x00\x01"
                + socket.inet_aton("127.0.0.1")
                + body_port_bytes(echo_port)
            )
            resp = recv_exactly(s, 10, time.time() + timeout)
            if resp[1] != 0:
                raise RuntimeError(f"socks5 connect failed code={resp[1]}")
        else:
            conn = f"CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\nHost: 127.0.0.1:{echo_port}\r\n\r\n"
            s.sendall(conn.encode())
            head, _ = read_headers(s, time.time() + timeout)
            if not head.startswith(b"HTTP/1.1 200"):
                raise RuntimeError(f"http connect failed: {head[:80]!r}")

        hdr = (
            f"POST {path} HTTP/1.1\r\n"
            f"Host: echo\r\n"
            f"Content-Length: {size}\r\n"
            f"Connection: close\r\n\r\n"
        ).encode()
        if send_chunk > 0:
            s.sendall(hdr)
            view = memoryview(body)
            for off in range(0, len(view), send_chunk):
                s.sendall(view[off:off + send_chunk])
                if chunk_delay_ms:
                    time.sleep(chunk_delay_ms / 1000.0)
        else:
            s.sendall(hdr + body)
        if cancel_after and size >= cancel_after:
            # Client-side mid-transfer cancellation/abrupt close: close after
            # a partial upload. The next cell in the same run checks recovery.
            s.close()
            return {"ok": False, "cancelled": True, "cancelled_after": cancel_after,
                    "front": mode, "size": size, "eof_sent": eof, "mode": "upload"}
        if eof:
            s.shutdown(socket.SHUT_WR)

        # Read response headers, then exactly Content-Length bytes. Do not
        # wait for EOF: the echo keeps HTTP/1.1 connections alive and a
        # correct relay must deliver the response without EOF.
        head, rest = read_headers(s, time.time() + timeout)
        lines = head.split(b"\r\n")
        status = int(lines[0].split()[1])
        cl = parse_content_length(head)
        if cl is None:
            cl = 0
        resp_body = rest
        while len(resp_body) < cl:
            chunk = s.recv(cl - len(resp_body))
            if not chunk:
                raise EOFError(f"response eof {len(resp_body)}/{cl}")
            if slow_read_ms:
                time.sleep(slow_read_ms / 1000.0)
            resp_body += chunk
        ok = status == 200 and hashlib.sha256(resp_body).hexdigest() == expected
        return {
            "ok": ok,
            "status": status,
            "resp_bytes": len(resp_body),
            "expected": size,
            "hash_ok": hashlib.sha256(resp_body).hexdigest() == expected,
            "eof_sent": eof,
            "mode": mode,
            "upload_bytes": size,
            "wall_s": round(time.time() - t0, 4),
        }
    finally:
        s.close()


def big_body(n):
    pattern = bytes(range(256))
    return (pattern * (n // 256 + 1))[:n]


def run_download_client(front_port, echo_port, size, eof, mode, timeout, close_header=True, slow_read_ms=0):
    s = socket.create_connection(("127.0.0.1", front_port), timeout=timeout)
    s.settimeout(timeout)
    t0 = time.time()
    try:
        if mode == "socks5":
            s.sendall(b"\x05\x01\x00")
            if recv_exactly(s, 2, time.time() + timeout) != b"\x05\x00":
                raise RuntimeError("socks5 auth failed")
            s.sendall(
                b"\x05\x01\x00\x01"
                + socket.inet_aton("127.0.0.1")
                + body_port_bytes(echo_port)
            )
            resp = recv_exactly(s, 10, time.time() + timeout)
            if resp[1] != 0:
                raise RuntimeError(f"socks5 connect failed code={resp[1]}")
        else:
            conn = f"CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\nHost: 127.0.0.1:{echo_port}\r\n\r\n"
            s.sendall(conn.encode())
            head, _ = read_headers(s, time.time() + timeout)
            if not head.startswith(b"HTTP/1.1 200"):
                raise RuntimeError(f"http connect failed: {head[:80]!r}")

        req = (
            f"POST /echo-big?n={size} HTTP/1.1\r\n"
            f"Host: echo\r\nContent-Length: 0\r\n"
            f"Connection: {'close' if close_header else 'keep-alive'}\r\n\r\n"
        ).encode()
        s.sendall(req)
        if eof:
            s.shutdown(socket.SHUT_WR)

        head, rest = read_headers(s, time.time() + timeout)
        lines = head.split(b"\r\n")
        status = int(lines[0].split()[1])
        cl = parse_content_length(head)
        if cl is None:
            cl = 0
        resp_body = rest
        while len(resp_body) < cl:
            chunk = s.recv(cl - len(resp_body))
            if not chunk:
                raise EOFError(f"response eof {len(resp_body)}/{cl}")
            if slow_read_ms:
                time.sleep(slow_read_ms / 1000.0)
            resp_body += chunk
        expected = big_body(size)
        ok = status == 200 and hashlib.sha256(resp_body).hexdigest() == hashlib.sha256(expected).hexdigest()
        return {
            "ok": ok,
            "status": status,
            "resp_bytes": len(resp_body),
            "expected": size,
            "hash_ok": hashlib.sha256(resp_body).hexdigest() == hashlib.sha256(expected).hexdigest(),
            "eof_sent": eof,
            "mode": mode,
            "download_bytes": size,
            "wall_s": round(time.time() - t0, 4),
        }
    finally:
        s.close()


def body_port_bytes(port):
    import struct

    return struct.pack(">H", port)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin-dir", required=True)
    ap.add_argument("--out-dir", required=True)
    ap.add_argument("--sizes", default="1024,2097152,2621440,3145728,4194304,8388608,10485760")
    ap.add_argument("--eofs", default="yes,no")
    ap.add_argument("--fronts", default="socks5,http")
    ap.add_argument("--transports", default="ws")
    ap.add_argument("--queue", default="256")
    ap.add_argument("--front-queue", default=None)
    ap.add_argument("--server-queue", default=None)
    ap.add_argument("--rep", type=int, default=1)
    ap.add_argument("--timeout", type=float, default=30.0)
    ap.add_argument("--send-chunk", type=int, default=0)
    ap.add_argument("--chunk-delay-ms", type=int, default=0)
    ap.add_argument("--download", action="store_true")
    ap.add_argument("--close-header", action="store_true")
    ap.add_argument("--fin-upstream", action="store_true")
    ap.add_argument("--slow-read-ms", type=int, default=0)
    ap.add_argument("--cancel-after", type=int, default=0)
    ap.add_argument("--keep-stack", action="store_true")
    args = ap.parse_args()

    os.makedirs(args.out_dir, exist_ok=True)
    work = tempfile.mkdtemp(prefix="p2_", dir=args.out_dir)
    echo_port, srv_port, socks_port, http_port = free_port(), free_port(), free_port(), free_port()
    procs = []
    logs = {}

    def start(name, cmd, logname):
        logpath = os.path.join(work, logname)
        logs[name] = logpath
        lf = open(logpath, "wb")
        p = subprocess.Popen(cmd, stdout=lf, stderr=subprocess.STDOUT)
        procs.append((p, lf, name))
        return p

    try:
        start("echo", [sys.executable, os.path.join(os.path.dirname(__file__), "wstp_echo.py"),
                       str(echo_port), os.path.join(work, "echo.log"), os.path.join(work, "spool")],
              "echo.log")
        wait_port(echo_port, procs[0][0], logs["echo"])

        wstp_client = os.path.join(args.bin_dir, "wstp-client")
        wstp_e0 = os.path.join(args.bin_dir, "wstp-e0")
        subprocess.run([wstp_client, "genkey", "--out", os.path.join(work, "server")], check=True,
                       stdout=subprocess.DEVNULL)
        subprocess.run([wstp_client, "genkey", "--out", os.path.join(work, "alice")], check=True,
                       stdout=subprocess.DEVNULL)
        users = os.path.join(work, "users.toml")
        subprocess.run([
            wstp_client, "admin-add-user", "--users", users, "--user", "alice",
            "--key", os.path.join(work, "alice"),
            "--grant", "socks5-e1", "--allow-cidr", "127.0.0.0/8",
        ], check=True, stdout=subprocess.DEVNULL)
        # test-only per-user cap; product default unchanged
        with open(users) as f:
            u = f.read()
        u = u.replace("max_sessions = 8", "max_sessions = 64")
        with open(users, "w") as f:
            f.write(u)

        front_queue = args.front_queue or args.queue
        server_queue = args.server_queue or args.queue

        start("server", [
            wstp_e0, "serve", "--listen", f"127.0.0.1:{srv_port}",
            "--transport", "both", "--mode", "relay", "--users", users,
            "--key", os.path.join(work, "server"),
            "--queue-capacity", server_queue,
        ], "server.log")
        wait_port(srv_port, procs[1][0], logs["server"])

        fronts = {}
        for front in args.fronts.split(","):
            port = socks_port if front == "socks5" else http_port
            sub = "http-connect" if front == "http" else front
            p = start(front, [
                wstp_client, sub, "--listen", f"127.0.0.1:{port}",
                "--url", f"http://127.0.0.1:{srv_port}",
                "--transport", args.transports.split(",")[0],
                "--key", os.path.join(work, "alice"),
                "--peer-spki", os.path.join(work, "server.spki.der"),
                "--queue-capacity", front_queue,
            ], f"front_{front}.log")
            wait_port(port, p, logs[front])
            fronts[front] = port

        results = []
        sizes = [int(x) for x in args.sizes.split(",")]
        eofs = [x == "yes" for x in args.eofs.split(",")]
        if args.fin_upstream:
            # EOF-dependent upstream: the echo responds only after FIN.
            eofs = [True]
        for size in sizes:
            payload = os.path.join(work, f"payload.{size}.bin")
            if not os.path.exists(payload):
                with open(payload, "wb") as f:
                    f.write(os.urandom(size))
            for eof in eofs:
                for front, port in fronts.items():
                    tag = f"{front}.s{size}.eof{int(eof)}.r{args.rep}"
                    try:
                        if args.download:
                            r = run_download_client(port, echo_port, size, eof, front, args.timeout,
                                                        args.close_header, args.slow_read_ms)
                            r["mode"] = "download"
                        else:
                            r = run_client(port, echo_port, size, eof, front, args.timeout, payload,
                                          args.send_chunk, args.chunk_delay_ms,
                                          "/echo-fin" if args.fin_upstream else "/echo/",
                                          args.slow_read_ms, args.cancel_after)
                            r["mode"] = "upload"
                        r["front"] = front
                        r["size"] = size
                        r["tag"] = tag
                        r["status_run"] = "ok"
                    except Exception as e:
                        r = {"ok": False, "error": f"{type(e).__name__}: {e}",
                             "front": front, "size": size, "tag": tag,
                             "eof_sent": eof, "status_run": "error"}
                    results.append(r)
                    print(json.dumps(r), flush=True)
                    with open(os.path.join(args.out_dir, "p2_results.jsonl"), "a") as f:
                        f.write(json.dumps(r) + "\n")
        summary = {
            "total": len(results),
            "ok": sum(1 for r in results if r.get("ok")),
            "failed": sum(1 for r in results if not r.get("ok")),
        }
        with open(os.path.join(args.out_dir, "p2_summary.json"), "w") as f:
            json.dump({"summary": summary, "results": results}, f, indent=2)
        print(json.dumps(summary), flush=True)
        return 0 if summary["failed"] == 0 else 1
    finally:
        if args.keep_stack:
            print(f"stack kept; logs in {work}", file=sys.stderr)
        else:
            for p, lf, name in reversed(procs):
                lf.close()
                if p.poll() is None:
                    p.kill()
                try:
                    p.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    pass


if __name__ == "__main__":
    sys.exit(main())