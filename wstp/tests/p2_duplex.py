#!/usr/bin/env python3
"""P3 full-duplex through the WSTP fronts (SOCKS5/HTTP CONNECT, WS).

Starts a raw TCP echo (immediate echo, full-duplex), a WSTP relay server,
and an independent front. The client opens a tunnel to the echo and then
sends a body while concurrently reading the echoed bytes, verifying the
stream hash. This exercises simultaneous upload+download through the relay
(half-close not required; no FIN dependency).
"""
import argparse
import hashlib
import json
import os
import socket
import subprocess
import sys
import threading
import time
import tempfile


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
            raise RuntimeError(f"process exited; see {logpath}")
        try:
            s = socket.create_connection(("127.0.0.1", port), timeout=0.2)
            s.close()
            return
        except OSError:
            time.sleep(0.02)
    raise RuntimeError(f"port {port} not ready; see {logpath}")


def raw_echo_server(port, stop, logpath):
    srv = socket.socket()
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", port))
    srv.listen(16)
    srv.settimeout(0.5)
    with open(logpath, "ab") as log:
        while not stop.is_set():
            try:
                conn, _ = srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            def handle(c):
                try:
                    c.settimeout(30)
                    while True:
                        data = c.recv(65536)
                        if not data:
                            break
                        c.sendall(data)
                except OSError:
                    pass
                finally:
                    c.close()
            threading.Thread(target=handle, args=(conn,), daemon=True).start()
    srv.close()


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


def run_duplex(front_port, echo_port, size, mode, timeout, payload):
    expected = hashlib.sha256(payload).hexdigest()
    s = socket.create_connection(("127.0.0.1", front_port), timeout=timeout)
    s.settimeout(timeout)
    try:
        if mode == "socks5":
            s.sendall(b"\x05\x01\x00")
            if recv_exactly(s, 2, time.time() + timeout) != b"\x05\x00":
                raise RuntimeError("socks5 auth failed")
            s.sendall(b"\x05\x01\x00\x01" + socket.inet_aton("127.0.0.1")
                      + (__import__("struct").pack(">H", echo_port)))
            resp = recv_exactly(s, 10, time.time() + timeout)
            if resp[1] != 0:
                raise RuntimeError(f"socks5 connect failed code={resp[1]}")
        else:
            s.sendall(f"CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\n"
                      f"Host: 127.0.0.1:{echo_port}\r\n\r\n".encode())
            head = b""
            while b"\r\n\r\n" not in head:
                chunk = s.recv(4096)
                if not chunk:
                    raise EOFError("eof in connect headers")
                head += chunk
            if not head.startswith(b"HTTP/1.1 200"):
                raise RuntimeError(f"http connect failed: {head[:80]!r}")

        result = {}

        def sender():
            view = memoryview(payload)
            off = 0
            while off < len(view):
                s.sendall(view[off:off + 65536])
                off += 65536

        t0 = time.time()
        st = threading.Thread(target=sender)
        st.start()
        got = recv_exactly(s, size, time.time() + timeout)
        st.join()
        result["ok"] = hashlib.sha256(got).hexdigest() == expected
        result["resp_bytes"] = len(got)
        result["expected"] = size
        result["hash_ok"] = result["ok"]
        result["wall_s"] = round(time.time() - t0, 4)
        return result
    finally:
        s.close()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin-dir", required=True)
    ap.add_argument("--out-dir", required=True)
    ap.add_argument("--sizes", default="1048576,10485760")
    ap.add_argument("--fronts", default="socks5,http")
    ap.add_argument("--transports", default="ws")
    ap.add_argument("--queue", default="256")
    ap.add_argument("--rep", type=int, default=1)
    ap.add_argument("--timeout", type=float, default=60.0)
    args = ap.parse_args()
    os.makedirs(args.out_dir, exist_ok=True)
    work = tempfile.mkdtemp(prefix="p2d_", dir=args.out_dir)
    echo_port, srv_port, socks_port, http_port = free_port(), free_port(), free_port(), free_port()
    procs = []

    def start(name, cmd, logname):
        lf = open(os.path.join(work, logname), "wb")
        p = subprocess.Popen(cmd, stdout=lf, stderr=subprocess.STDOUT)
        procs.append((p, lf, name))
        return p

    stop = threading.Event()
    # Raw TCP echo (immediate echo => full-duplex) in a daemon thread.
    raw_log = os.path.join(work, "echo.log")
    open(raw_log, "wb").close()
    threading.Thread(target=raw_echo_server, args=(echo_port, stop, raw_log), daemon=True).start()

    wstp_client = os.path.join(args.bin_dir, "wstp-client")
    wstp_e0 = os.path.join(args.bin_dir, "wstp-e0")
    subprocess.run([wstp_client, "genkey", "--out", os.path.join(work, "server")], check=True,
                   stdout=subprocess.DEVNULL)
    subprocess.run([wstp_client, "genkey", "--out", os.path.join(work, "alice")], check=True,
                   stdout=subprocess.DEVNULL)
    users = os.path.join(work, "users.toml")
    subprocess.run([wstp_client, "admin-add-user", "--users", users, "--user", "alice",
                    "--key", os.path.join(work, "alice"), "--grant", "socks5-e1",
                    "--allow-cidr", "127.0.0.0/8"], check=True, stdout=subprocess.DEVNULL)
    with open(users) as f:
        u = f.read()
    u = u.replace("max_sessions = 8", "max_sessions = 64")
    with open(users, "w") as f:
        f.write(u)

    start("server", [wstp_e0, "serve", "--listen", f"127.0.0.1:{srv_port}",
                    "--transport", "both", "--mode", "relay", "--users", users,
                    "--key", os.path.join(work, "server"),
                    "--queue-capacity", args.queue], "server.log")
    wait_port(srv_port, procs[0][0], os.path.join(work, "server.log"))
    fronts = {}
    for front in args.fronts.split(","):
        port = socks_port if front == "socks5" else http_port
        sub = "http-connect" if front == "http" else front
        p = start(front, [wstp_client, sub, "--listen", f"127.0.0.1:{port}",
                         "--url", f"http://127.0.0.1:{srv_port}",
                         "--transport", args.transports.split(",")[0],
                         "--key", os.path.join(work, "alice"),
                         "--peer-spki", os.path.join(work, "server.spki.der"),
                         "--queue-capacity", args.queue], f"front_{front}.log")
        wait_port(port, p, os.path.join(work, f"front_{front}.log"))
        fronts[front] = port

    results = []
    try:
        for size in [int(x) for x in args.sizes.split(",")]:
            payload = os.urandom(size)
            for eof in ([False]):  # full-duplex: no app half-close needed
                for front, port in fronts.items():
                    tag = f"{front}.duplex.s{size}.r{args.rep}"
                    try:
                        r = run_duplex(port, echo_port, size, front, args.timeout, payload)
                        r.update(front=front, size=size, tag=tag, mode="duplex",
                                 eof_sent=False, status_run="ok")
                    except Exception as e:
                        r = {"ok": False, "error": f"{type(e).__name__}: {e}",
                             "front": front, "size": size, "tag": tag,
                             "eof_sent": False, "status_run": "error"}
                    results.append(r)
                    print(json.dumps(r), flush=True)
                    with open(os.path.join(args.out_dir, "p2_duplex_results.jsonl"), "a") as f:
                        f.write(json.dumps(r) + "\n")
        summary = {"total": len(results), "ok": sum(1 for r in results if r.get("ok")),
                   "failed": sum(1 for r in results if not r.get("ok"))}
        with open(os.path.join(args.out_dir, "p2_duplex_summary.json"), "w") as f:
            json.dump({"summary": summary, "results": results}, f, indent=2)
        print(json.dumps(summary), flush=True)
        return 0 if summary["failed"] == 0 else 1
    finally:
        stop.set()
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