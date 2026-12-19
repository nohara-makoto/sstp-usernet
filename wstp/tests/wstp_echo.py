#!/usr/bin/env python3
"""HTTP echo server for WSTP matrix cells.

Receives a request of Content-Length N, spools it to a temporary file, logs
request-id correlated events (RECV_FULL / RESP_DONE) to a log, and returns
the exact bytes with X-Echo-Request-Id. It never logs payloads. The caller
verifies SHA256 and the matching server-side events.
"""
import os
import sys
import tempfile
import threading
import socket
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import uuid

port = int(sys.argv[1])
log_path = sys.argv[2]
spool_dir = sys.argv[3]
os.makedirs(spool_dir, exist_ok=True)
lock = threading.Lock()


def log(rid, event, **fields):
    parts = [rid, event] + [f"{k}={v}" for k, v in fields.items()]
    line = " ".join(parts) + "\n"
    with lock:
        with open(log_path, "ab") as f:
            f.write(line.encode())


class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def _big_body(self, n):
        pattern = bytes(range(256))
        return (pattern * (n // 256 + 1))[:n]

    def _handle(self):
        if self.path.startswith("/echo-fin"):
            # EOF-dependent upstream: respond only after the request side
            # FIN is observed. Used by the P2 test to determine whether the
            # existing wire can propagate TCP FIN correctly.
            cl = int(self.headers.get("Content-Length", "0"))
            rid = uuid.uuid4().hex
            log(rid, "REACH", method=self.command, path=self.path)
            buf = bytearray()
            remaining = cl
            while remaining > 0:
                chunk = self.rfile.read(min(65536, remaining))
                if not chunk:
                    log(rid, "RECV_SHORT", received=len(buf), expected=cl)
                    self.send_response(400)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
                buf.extend(chunk)
                remaining -= len(chunk)
            log(rid, "RECV_FULL", bytes=len(buf))
            self.connection.settimeout(5.0)
            try:
                b = self.rfile.read(1)
                if b == b"":
                    log(rid, "FIN_SEEN")
                    self.send_response(200)
                    self.send_header("Content-Type", "application/octet-stream")
                    self.send_header("Content-Length", str(len(buf)))
                    self.send_header("X-Echo-Request-Id", rid)
                    self.end_headers()
                    self.wfile.write(bytes(buf))
                    self.wfile.flush()
                    log(rid, "RESP_DONE", bytes=len(buf))
                else:
                    log(rid, "FIN_UNEXPECTED")
                    self.send_response(400)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
            except socket.timeout:
                log(rid, "NO_FIN_TIMEOUT")
                self.send_response(408)
                self.send_header("Content-Length", "0")
                self.end_headers()
            finally:
                self.connection.settimeout(None)
            return
        if self.path.startswith("/echo-big"):
            from urllib.parse import parse_qs, urlparse

            n = int(parse_qs(urlparse(self.path).query).get("n", ["0"])[0])
            rid = uuid.uuid4().hex
            log(rid, "REACH", method=self.command, path=self.path)
            # Drain the (small) request body before responding.
            cl = int(self.headers.get("Content-Length", "0"))
            remaining = cl
            while remaining > 0:
                chunk = self.rfile.read(min(65536, remaining))
                if not chunk:
                    break
                remaining -= len(chunk)
            log(rid, "RECV_START", expected=n)
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Length", str(n))
            self.send_header("X-Echo-Request-Id", rid)
            self.end_headers()
            body = self._big_body(n)
            written = 0
            try:
                while written < n:
                    chunk = body[written:written + 65536]
                    self.wfile.write(chunk)
                    written += len(chunk)
                self.wfile.flush()
                log(rid, "RECV_FULL", bytes=n)
                log(rid, "RESP_DONE", bytes=written)
            except Exception as e:
                log(rid, "ERROR", error=type(e).__name__)
                raise
            return
        n = int(self.headers.get("Content-Length", "0"))
        rid = uuid.uuid4().hex
        log(rid, "REACH", method=self.command)
        log(rid, "RECV_START", expected=n)
        tmp = tempfile.NamedTemporaryFile(delete=False, dir=spool_dir)
        tmp_path = tmp.name
        received = 0
        try:
            while received < n:
                chunk = self.rfile.read(min(65536, n - received))
                if not chunk:
                    log(rid, "RECV_SHORT", received=received, expected=n)
                    self.send_response(400)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
                tmp.write(chunk)
                received += len(chunk)
            tmp.flush()
            tmp.close()
            log(rid, "RECV_FULL", bytes=received)
            with open(tmp_path, "rb") as body:
                log(rid, "RESP_START", bytes=received)
                self.send_response(200)
                self.send_header("Content-Type", "application/octet-stream")
                self.send_header("Content-Length", str(received))
                self.send_header("X-Echo-Request-Id", rid)
                self.end_headers()
                written = 0
                while True:
                    chunk = body.read(65536)
                    if not chunk:
                        break
                    self.wfile.write(chunk)
                    written += len(chunk)
            log(rid, "RESP_DONE", bytes=written)
        except Exception as e:
            log(rid, "ERROR", error=type(e).__name__)
            raise
        finally:
            try:
                tmp.close()
            except Exception:
                pass
            try:
                os.unlink(tmp_path)
            except OSError:
                pass

    do_GET = _handle
    do_POST = _handle

    def log_message(self, *a):
        pass


ThreadingHTTPServer(("127.0.0.1", port), H).serve_forever()