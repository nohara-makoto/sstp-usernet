#!/usr/bin/env python3
"""Probe: does a client that keeps its write side open after the HTTP request
body survive a >2 MiB POST through WSTP, while curl (which may half-close)
does not?

This is a diagnostic, not a product test. It starts the same WSTP server /
front / echo setup as wstp_matrix.sh, runs a curl POST and a raw keep-write
POST, and prints both results. It only starts/kills its own PIDs.
"""
import argparse
import hashlib
import os
import re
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


def wait_port(port, proc, log, timeout=5.0):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if proc is not None and proc.poll() is not None:
            raise RuntimeError(f"process exited: {log}\n{open(log, errors='replace').read()[-2000:]}")
        try:
            s = socket.create_connection(("127.0.0.1", port), timeout=0.2)
            s.close()
            return
        except OSError:
            time.sleep(0.05)
    raise RuntimeError(f"port {port} not ready: {log}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin-dir", default="/home/makoto/build/r21/target/debug")
    ap.add_argument("--size", type=int, default=4 * 1024 * 1024)
    ap.add_argument("--front", choices=["socks5", "http"], default="socks5")
    ap.add_argument("--outdir", default="/home/makoto/build/tmp/wstp_halfclose_probe")
    args = ap.parse_args()

    os.makedirs(args.outdir, exist_ok=True)
    work = tempfile.mkdtemp(prefix="halfclose_", dir=args.outdir)
    pids = []
    try:
        echo = free_port()
        srv = free_port()
        front_port = free_port()
        shutil.copy("/home/makoto/sstp-client/wstp/tests/wstp_echo.py", work + "/echo.py")
        log = open(work + "/echo.log", "ab")
        echo_p = subprocess.Popen(
            [sys.executable, work + "/echo.py", str(echo), work + "/echo.log", work + "/spool"],
            stdout=log, stderr=subprocess.STDOUT,
        )
        pids.append(echo_p)
        wait_port(echo, echo_p, work + "/echo.log")

        wstp_e0 = args.bin_dir + "/wstp-e0"
        wstp_client = args.bin_dir + "/wstp-client"
        for name in ("server", "alice", "bob"):
            subprocess.run([wstp_client, "genkey", "--out", f"{work}/{name}"],
                           check=True, capture_output=True)
        subprocess.run([
            wstp_client, "admin-add-user", "--users", work + "/users.toml",
            "--user", "alice", "--key", work + "/alice", "--grant", "socks5-e1",
            "--allow-cidr", "127.0.0.0/8",
        ], check=True, capture_output=True)
        users = open(work + "/users.toml").read()
        users = re.sub(r"max_sessions\s*=\s*\d+", "max_sessions = 64", users)
        open(work + "/users.toml", "w").write(users)

        srv_log = open(work + "/server.log", "ab")
        srv_p = subprocess.Popen([
            wstp_e0, "serve", "--listen", f"127.0.0.1:{srv}", "--transport", "both",
            "--mode", "relay", "--users", work + "/users.toml", "--key", work + "/server",
            "--queue-capacity", "256",
        ], stdout=srv_log, stderr=subprocess.STDOUT)
        pids.append(srv_p)
        wait_port(srv, srv_p, work + "/server.log")

        sub = "http-connect" if args.front == "http" else "socks5"
        front_log = open(work + f"/front_{args.front}.log", "ab")
        front_p = subprocess.Popen([
            wstp_client, sub, "--listen", f"127.0.0.1:{front_port}",
            "--url", f"http://127.0.0.1:{srv}", "--transport", "ws",
            "--key", work + "/alice", "--peer-spki", work + "/server.spki.der",
            "--queue-capacity", "256",
        ], stdout=front_log, stderr=subprocess.STDOUT)
        pids.append(front_p)
        wait_port(front_port, front_p, work + f"/front_{args.front}.log")

        payload = os.urandom(args.size)
        expected = hashlib.sha256(payload).hexdigest()
        payload_path = work + "/payload.bin"
        open(payload_path, "wb").write(payload)

        if args.front == "socks5":
            curl_cmd = [
                "curl", "--silent", "--show-error", "--fail", "--noproxy", "",
                "--socks5-hostname", f"127.0.0.1:{front_port}", "--max-time", "30",
                "-X", "POST", "--data-binary", "@" + payload_path,
                f"http://127.0.0.1:{echo}/echo/", "-o", work + "/curl.out",
                "-w", "%{http_code}|%{time_total}|%{size_upload}|%{size_download}",
            ]
        else:
            curl_cmd = [
                "curl", "--silent", "--show-error", "--fail", "--noproxy", "",
                "--proxy", f"http://127.0.0.1:{front_port}", "--proxytunnel",
                "--max-time", "30", "-X", "POST", "--data-binary", "@" + payload_path,
                f"http://127.0.0.1:{echo}/echo/", "-o", work + "/curl.out",
                "-w", "%{http_code}|%{time_total}|%{size_upload}|%{size_download}",
            ]
        cp = subprocess.run(curl_cmd, capture_output=True, text=True)
        print(f"CURL rc={cp.returncode} meta={cp.stdout.strip()} err={cp.stderr[:200]}")

        # Raw keep-write POST: send the full body and keep the write side open.
        s = socket.create_connection(("127.0.0.1", front_port), timeout=5)
        if args.front == "socks5":
            s.sendall(b"\x05\x01\x00")
            assert s.recv(2) == b"\x05\x00"
            s.sendall(b"\x05\x01\x00\x01" + bytes([127, 0, 0, 1]) + echo.to_bytes(2, "big"))
            rep = s.recv(10)
            assert rep[1] == 0, rep
        else:
            s.sendall(f"CONNECT 127.0.0.1:{echo} HTTP/1.1\r\nHost: 127.0.0.1:{echo}\r\n\r\n".encode())
            status = s.recv(4096).split(b"\r\n")[0]
            assert b"200" in status, status

        headers = (
            f"POST /echo/ HTTP/1.1\r\n"
            f"Host: 127.0.0.1:{echo}\r\n"
            f"Content-Length: {args.size}\r\n"
            f"Connection: keep-alive\r\n\r\n"
        ).encode()
        s.sendall(headers)
        sent = 0
        chunk = 64 * 1024
        view = memoryview(payload)
        while sent < args.size:
            n = min(chunk, args.size - sent)
            s.sendall(view[sent:sent + n])
            sent += n
        # Do NOT shutdown write. Read the full response while the write side
        # remains open.
        resp = b""
        header_end = resp.find(b"\r\n\r\n")
        while header_end < 0:
            b = s.recv(65536)
            if not b:
                break
            resp += b
            header_end = resp.find(b"\r\n\r\n")
        if header_end >= 0:
            head, rest = resp[:header_end], resp[header_end + 4:]
            m = None
            for line in head.split(b"\r\n"):
                if line.lower().startswith(b"content-length:"):
                    m = int(line.split(b":", 1)[1].strip())
            need = m if m is not None else args.size
            while len(rest) < need:
                b = s.recv(65536)
                if not b:
                    break
                rest += b
            ok = len(rest) == args.size and hashlib.sha256(rest).hexdigest() == expected
            status_line = head.split(b"\r\n")[0]
            print(f"KEEPWRITE status={status_line!r} bytes={len(rest)} sha_ok={ok}")
        else:
            print(f"KEEPWRITE no response headers, got {len(resp)} bytes")
        s.close()

        print(f"EVIDENCE={work}")
    finally:
        for p in reversed(pids):
            if p.poll() is None:
                p.terminate()
        for p in pids:
            try:
                p.wait(timeout=3)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait(timeout=2)


if __name__ == "__main__":
    main()