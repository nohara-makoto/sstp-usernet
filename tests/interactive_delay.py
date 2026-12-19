#!/usr/bin/env python3
"""R22 interactive-under-load latency harness.

Reproduces the management-circuit scenario: 10 MiB x N parallel background
transfers plus a long-lived TCP connection carrying small echo requests
(1/16/64/256/1024 bytes) at 100/250/500 ms intervals. Supports SSTP and
WSTP, SOCKS5 and HTTP CONNECT fronts, and inject/Engine.IO queue capacities
64/256/512. Records per-request RTT with unique sequences, checks for
missing/duplicate/reordered/mismatched responses, separates connection
establishment from established-connection RTT, and measures load throughput,
overlap time, server/client RSS/PSS (smaps_rollup, one read for Pss and
Private_Dirty/Anonymous), and observable Full/drop counters.

This is a QA harness, not a product runtime dependency. It uses only local
loopback/test credentials and a dedicated test CA; no OS network changes.
"""
import argparse
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SIZES = [1, 16, 64, 256, 1024]
INTERVALS = [0.100, 0.250, 0.500]
CELLS = [(s, iv) for s in SIZES for iv in INTERVALS]
LOAD_NAME = "10miB.bin"


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


def wait_port(port, proc, log, timeout=15.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if proc is not None and proc.poll() is not None:
            raise RuntimeError(f"process exited before port {port}: {log.read_text(errors='replace')[-2000:]}")
        try:
            s = socket.socket()
            s.settimeout(0.2)
            s.connect(("127.0.0.1", port))
            s.close()
            return
        except OSError:
            time.sleep(0.05)
    raise RuntimeError(f"port {port} not ready: {log.read_text(errors='replace')[-2000:]}")


def read_smaps(pid):
    """One smaps_rollup read: Pss/Private_Dirty/Anonymous together (R15)."""
    try:
        text = Path(f"/proc/{pid}/smaps_rollup").read_text()
    except OSError:
        return None
    d = {}
    for line in text.splitlines():
        if ":" not in line:
            continue
        k, v = line.split(":", 1)
        if k in ("Rss", "Pss", "Private_Dirty", "Anonymous", "Shared_Clean", "Private_Clean"):
            try:
                d[k] = int(v.strip().split()[0])
            except ValueError:
                pass
    try:
        d["fds"] = len(os.listdir(f"/proc/{pid}/fd"))
    except OSError:
        d["fds"] = None
    return d


class Sampler(threading.Thread):
    def __init__(self, pid_sets, interval=0.5):
        super().__init__(daemon=True)
        self.pid_sets = pid_sets  # list of (role, pid)
        self.interval = interval
        self.samples = []
        self.stop_evt = threading.Event()

    def run(self):
        while not self.stop_evt.is_set():
            for role, pid in self.pid_sets:
                if pid is None:
                    continue
                s = read_smaps(pid)
                if s is not None:
                    self.samples.append({"role": role, "pid": pid, "t": time.monotonic(), **s})
            self.stop_evt.wait(self.interval)

    def summary(self):
        if not self.samples:
            return {}
        out = {}
        for role in sorted({s["role"] for s in self.samples}):
            rs = [s for s in self.samples if s["role"] == role]
            def mx(k):
                vals = [s[k] for s in rs if isinstance(s.get(k), int)]
                return max(vals) if vals else None
            out[role] = {
                "max_pss_kb": mx("Pss"),
                "max_rss_kb": mx("Rss"),
                "max_private_dirty_kb": mx("Private_Dirty"),
                "max_anonymous_kb": mx("Anonymous"),
                "max_fds": mx("fds"),
                "samples": len(rs),
            }
        return out


_RECV_BUFS = {}


def recvn_line(sock, deadline=None):
    # Read one newline-terminated line while preserving leftover bytes
    # (an HTTP 200 response can arrive as status line + blank line in one
    # segment; dropping the tail would hang the next read). Buffers are
    # keyed by socket id and dropped when the connection closes.
    buf = _RECV_BUFS.get(id(sock), b"")
    while True:
        if b"\n" in buf:
            line, buf = buf.split(b"\n", 1)
            _RECV_BUFS[id(sock)] = buf
            return line + b"\n"
        if deadline is not None:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                _RECV_BUFS[id(sock)] = buf
                raise TimeoutError("line deadline exceeded")
            sock.settimeout(remaining)
        chunk = sock.recv(65536)
        if not chunk:
            _RECV_BUFS[id(sock)] = buf
            raise ConnectionError("peer closed")
        buf += chunk


def drop_buf(sock):
    _RECV_BUFS.pop(id(sock), None)


def socks5_connect(host, port, dst_host, dst_port):
    s = socket.create_connection((host, port), timeout=5)
    s.sendall(b"\x05\x01\x00")
    hdr = b""
    while len(hdr) < 2:
        chunk = s.recv(2 - len(hdr))
        if not chunk:
            raise ConnectionError("socks5 reply closed")
        hdr += chunk
    if hdr[0] != 5 or hdr[1] != 0:
        raise OSError(f"socks5 method/reply failure: {hdr!r}")
    ip = socket.inet_aton(dst_host)
    s.sendall(b"\x05\x01\x00\x01" + ip + dst_port.to_bytes(2, "big"))
    resp = b""
    while len(resp) < 4:
        chunk = s.recv(4 - len(resp))
        if not chunk:
            raise ConnectionError("socks5 connect reply closed")
        resp += chunk
    if resp[1] != 0:
        raise OSError(f"socks5 connect failed: {resp[1]}")
    return s


def http_connect(host, port, dst_host, dst_port):
    s = socket.create_connection((host, port), timeout=5)
    req = f"CONNECT {dst_host}:{dst_port} HTTP/1.1\r\nHost: {dst_host}:{dst_port}\r\n\r\n".encode()
    s.sendall(req)
    status = recvn_line(s).decode("latin1")
    if not status.startswith("HTTP/1.1 200") and not status.startswith("HTTP/1.0 200"):
        raise OSError(f"http connect failed: {status!r}")
    while True:
        line = recvn_line(s)
        if line in (b"\r\n", b"\n"):
            break
    return s


def open_front(front, host, port, dst_host, dst_port):
    if front == "socks5":
        return socks5_connect(host, port, dst_host, dst_port)
    return http_connect(host, port, dst_host, dst_port)


def interactive(front, front_host, front_port, dst_host, dst_port, per_cell,
                max_sec, min_samples, stop_event=None, idle_mode=False):
    """One long-lived connection; unique seq per request; verifies echo.

    Returns (records, info). On timeout, the connection is reopened and the
    request counted missing; reconnects are recorded.
    """
    t0 = time.monotonic()
    s = open_front(front, front_host, front_port, dst_host, dst_port)
    connect_time = time.monotonic() - t0
    s.settimeout(5.0)
    try:
        s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    except OSError:
        pass
    # Warm this same connection (first-packet/flow setup) and discard the
    # exchange so measured RTT is steady-state on the established connection.
    warmup_line = b"warmup 0 1 x\n"
    warmup_ok = False
    warmup_rtt = None
    try:
        w0 = time.monotonic()
        s.sendall(warmup_line)
        wresp = recvn_line(s, deadline=w0 + 5.0)
        warmup_rtt = (time.monotonic() - w0) * 1000.0
        warmup_ok = wresp == warmup_line
    except (TimeoutError, ConnectionError, OSError):
        warmup_ok = False
    records = []
    seq = 0
    seen_seqs = set()
    reconnects = 0
    cell_idx = 0
    cell_taken = 0
    cell_start = None
    next_at = None
    last_size = None
    last_interval = None
    end = t0 + max_sec
    while True:
        if stop_event is not None:
            if stop_event.is_set() and len(records) >= min_samples:
                break
        else:
            if len(records) >= per_cell * len(CELLS):
                break
        if time.monotonic() > end:
            break
        size, interval = CELLS[cell_idx % len(CELLS)]
        if (size, interval) != (last_size, last_interval):
            cell_start = time.monotonic()
            next_at = cell_start
            last_size, last_interval = size, interval
            cell_taken = 0
        now = time.monotonic()
        if next_at is None or now < next_at:
            time.sleep(min(next_at - now, 0.5) if next_at else 0)
            continue
        payload = "".join(chr(33 + (seq * 7 + i) % 90) for i in range(size))
        line = f"{seq} {size} {payload}\n".encode()
        send_at = time.monotonic()
        next_at = send_at + interval
        ok = True
        err = None
        rtt = None
        resp_line = None
        resp_seq = None
        resp_size = None
        seq_bad = False
        dup = False
        try:
            s.sendall(line)
            resp_line = recvn_line(s, deadline=send_at + 5.0)
            rtt = (time.monotonic() - send_at) * 1000.0
            if resp_line != line:
                ok = False
                err = "content_mismatch"
            parts = resp_line.split(b" ", 2)
            try:
                resp_seq = int(parts[0])
                resp_size = int(parts[1])
            except (ValueError, IndexError):
                resp_seq = -1
                resp_size = -1
            seq_bad = resp_seq != seq or resp_size != size
            dup = resp_seq in seen_seqs
            if resp_seq >= 0:
                seen_seqs.add(resp_seq)
        except (TimeoutError, ConnectionError, OSError) as e:
            ok = False
            err = f"timeout:{type(e).__name__}" if isinstance(e, TimeoutError) else f"conn:{type(e).__name__}"
            try:
                s.close()
            finally:
                drop_buf(s)
            reconnects += 1
            try:
                s = open_front(front, front_host, front_port, dst_host, dst_port)
                s.settimeout(5.0)
                try:
                    s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                except OSError:
                    pass
            except OSError as e2:
                err = f"reopen_failed:{e2}"
        records.append({
            "seq": seq, "size": size, "interval_ms": interval * 1000.0,
            "t_abs": time.monotonic(),
            "rtt_ms": rtt, "ok": ok, "err": err,
            "content_mismatch": bool(ok and resp_line != line),
            "seq_mismatch": bool(ok and seq_bad),
            "duplicate_seq": bool(ok and dup),
        })
        seq += 1
        cell_taken += 1
        # Advance cells after per_cell samples, or at the end of a cell block.
        if cell_taken >= per_cell:
            cell_idx += 1
            cell_taken = 0
    try:
        s.close()
    finally:
        drop_buf(s)
    info = {
        "connect_time_ms": connect_time * 1000.0,
        "reconnects": reconnects,
        "duration_sec": time.monotonic() - t0,
        "samples": len(records),
        "warmup_ok": warmup_ok,
        "warmup_rtt_ms": warmup_rtt,
    }
    return records, info


def pct(vals, q):
    if not vals:
        return None
    v = sorted(vals)
    # Nearest-rank: ceil(q*n)-1, clamped (fixes small-n upper-bound bias).
    import math
    i = min(len(v) - 1, max(0, math.ceil(q * len(v)) - 1))
    return v[i]


def summarize(records, info):
    oks = [r for r in records if r["ok"] and r["rtt_ms"] is not None]
    all_rtt = [r["rtt_ms"] for r in records if r["rtt_ms"] is not None]
    out = {
        "samples": len(records),
        "ok": len(oks),
        "timeouts_or_errors": sum(1 for r in records if not r["ok"]),
        "content_mismatch": sum(1 for r in records if r.get("content_mismatch")),
        "reorder_or_duplicate": sum(
            1 for r in records
            if r.get("seq_mismatch") or r.get("duplicate_seq")
        ),
        "p50_ms": pct(all_rtt, 0.50),
        "p95_ms": pct(all_rtt, 0.95),
        "p99_ms": pct(all_rtt, 0.99),
        "max_ms": max(all_rtt) if all_rtt else None,
        "by_cell": {},
    }
    for size in SIZES:
        for iv in INTERVALS:
            vals = [r["rtt_ms"] for r in oks if r["size"] == size and abs(r["interval_ms"] - iv * 1000.0) < 1]
            if vals:
                out["by_cell"][f"{size}_{int(iv*1000)}"] = {
                    "n": len(vals),
                    "p50_ms": pct(vals, 0.50),
                    "p95_ms": pct(vals, 0.95),
                    "max_ms": max(vals),
                }
    out.update(info)
    out["integrity_ok"] = (
        out["content_mismatch"] == 0
        and out["reorder_or_duplicate"] == 0
        and out["timeouts_or_errors"] == 0
    )
    return out


def curl_cmd(front, port, url, out, limit_rate=None):
    cmd = ["curl", "--silent", "--show-error", "--fail", "--noproxy", ""]
    if front == "socks5":
        cmd += ["--socks5-hostname", f"127.0.0.1:{port}"]
    else:
        # The HTTP CONNECT front only accepts CONNECT; force the tunnel even
        # for plain-http URLs (otherwise curl sends a proxy GET and gets 400).
        cmd += ["--proxytunnel", "-x", f"http://127.0.0.1:{port}"]
    cmd += ["--max-time", "180"]
    if limit_rate and limit_rate > 0:
        # Per-connection rate limit; the load driver launches `par` curls,
        # so the aggregate load is approximately limit_rate * par.
        cmd += ["--limit-rate", str(limit_rate)]
    cmd += ["-o", out, url]
    return cmd


def load_driver(front, port, url, par, outdir, ready, done, result, error_evt, limit_rate=0):
    outdir = Path(outdir)
    outdir.mkdir(parents=True, exist_ok=True)
    errlog = outdir / "curl_stderr.log"
    procs = []
    t_start = time.monotonic()
    active = False
    try:
        for i in range(par):
            out = str(outdir / f"load_{i}.bin")
            errf = open(errlog, "ab")
            procs.append((subprocess.Popen(curl_cmd(front, port, url, out, limit_rate),
                                          stdout=subprocess.DEVNULL,
                                          stderr=errf), out, t_start, errf))
        # Confirm real progress before calling the load active; the
        # interactive phase must overlap actual transfer, not a cold start.
        deadline = t_start + 10
        while time.monotonic() < deadline:
            alive = sum(1 for p, _, _, _ in procs if p.poll() is None)
            nbytes = 0
            for _, out, _, _ in procs:
                try:
                    nbytes += os.path.getsize(out)
                except OSError:
                    pass
            if alive > 0 and nbytes > 0:
                active = True
                result["active_at"] = time.monotonic()
                ready.set()
                break
            if all(p.poll() is not None for p, _, _, _ in procs):
                break
            time.sleep(0.05)
        if not active:
            for p, _, _, errf in procs:
                if p.poll() is None:
                    p.kill()
                errf.close()
            try:
                err_tail = errlog.read_text(errors="replace")[-2000:]
            except OSError:
                err_tail = ""
            result.update({
                "active": False,
                "error": "load_not_active",
                "error_log": err_tail,
            })
            error_evt.set()
            ready.set()
            done.set()
            return
        for p, _, _, errf in procs:
            try:
                p.wait(timeout=200)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait(timeout=2)
            finally:
                errf.close()
        results = []
        for p, out, _, _ in procs:
            try:
                rc = p.wait(timeout=2)
            except subprocess.TimeoutExpired:
                p.kill()
                rc = -1
            try:
                n = os.path.getsize(out)
            except OSError:
                n = 0
            results.append({"rc": rc, "bytes": n})
        total = sum(r["bytes"] for r in results)
        wall = time.monotonic() - t_start
        result.update({
            "active": True,
            "procs": results,
            "total_bytes": total,
            "wall_sec": wall,
            "throughput_mibs": (total / (1024 * 1024)) / wall if wall > 0 else None,
        })
    except Exception as e:  # noqa: BLE001 - surface load setup failures
        for p, _, _, errf in procs:
            if p.poll() is None:
                p.kill()
            errf.close()
        result.update({"active": False, "error": f"load_driver_error: {e}"})
        error_evt.set()
    finally:
        result.setdefault("done_at", time.monotonic())
        ready.set()
        done.set()


def parse_full_rate(log_path, offset):
    """Parse observable inject/queue drop counters from a log offset.

    SSTP: per-session 'usernet inject stats at drop' with ipv4_attempts/
    ipv4_success/ipv4_full. WSTP: UDP reply queue-full drops (TCP full is
    not exposed in v0.1). Returns a dict; NOT_EXPOSED when no counter lines.
    """
    try:
        with open(log_path, "rb") as f:
            f.seek(offset)
            data = f.read().decode("utf-8", "replace")
    except OSError:
        return {"state": "NOT_EXPOSED", "reason": "log_unreadable"}
    attempts = success = full = 0
    found = False
    udp_drops = 0
    for line in data.splitlines():
        if "ipv4_attempts" in line or "ipv4_full" in line:
            m = re.search(r"ipv4_attempts:\s*(\d+)", line)
            sv = re.search(r"ipv4_success:\s*(\d+)", line)
            f_ = re.search(r"ipv4_full:\s*(\d+)", line)
            if m:
                # Snapshots are cumulative per session; this harness uses a
                # single SSTP client session, so max (the final snapshot)
                # is the total. Summing multi-session snapshots would
                # double-count.
                attempts = max(attempts, int(m.group(1)))
                found = True
            if sv:
                success = max(success, int(sv.group(1)))
            if f_:
                full = max(full, int(f_.group(1)))
        if "queue full" in line.lower() or "drops" in line.lower():
            if "udp" in line.lower():
                m = re.search(r"(\d+)", line)
                if m:
                    udp_drops += int(m.group(1))
                    found = True
    if not found:
        return {"state": "NOT_EXPOSED", "reason": "no_counter_lines"}
    out = {
        "state": "OK",
        "ipv4_attempts": attempts,
        "ipv4_success": success,
        "ipv4_full": full,
        "full_rate": (full / attempts) if attempts else None,
        "udp_queue_full_drops": udp_drops or None,
    }
    if attempts == 0:
        # WSTP exposes UDP reply-queue drops (debug log) but not TCP
        # inject/full counters; never report a fake zero.
        out["tcp_full_rate"] = "NOT_EXPOSED"
        out["tcp_full_state"] = "NOT_EXPOSED"
    else:
        out["tcp_full_rate"] = out["full_rate"]
        out["tcp_full_state"] = "OK"
    return out


class Stack:
    def __init__(self, tmp, transport, queue, srv, socks, http, echo, load):
        self.tmp = tmp
        self.transport = transport
        self.queue = queue
        self.srv = srv
        self.socks = socks
        self.http = http
        self.procs = []
        self.logs = {}
        self.offsets = {}
        self.echo_port = echo
        self.load_port = load

    def _wait(self, port, proc, log):
        wait_port(port, proc, log)

    def start(self, client_bin, server_bin, qa_setup, wstp_client, wstp_e0,
              echo_script, http_dir, load_bytes):
        if self.transport == "sstp":
            server_dir = self.tmp / "server"
            if server_dir.exists():
                shutil.rmtree(server_dir)
            env = os.environ.copy()
            env["SSTP_USERNET_INJECT_QUEUE_CAP"] = str(self.queue)
            env["SSTP_USERNET_INJECT_STATS"] = "1"
            env["RUST_LOG"] = "usernet-stats=info"
            subprocess.run([
                qa_setup, "--output-dir", str(server_dir),
                "--listen", f"127.0.0.1:{self.srv}",
                "--gateway-port", str(self.echo_port),
                "--username", "alice", "--password", "clientPass",
            ], check=True, capture_output=True)
            cfg = server_dir / "config.toml"
            text = cfg.read_text()
            text = re.sub(
                r"tcp_ports = \[([^\]]*)\]",
                lambda m: "tcp_ports = [" + ", ".join(
                    str(x) for x in [self.echo_port, self.load_port]
                ) + "]",
                text,
            )
            cfg.write_text(text)
            pw = self.tmp / "pw"
            pw.write_text("clientPass\n")
            pw.chmod(0o600)
            prof = self.tmp / "client.toml"
            prof.write_text(
                'name = "r22"\n'
                f"server = \"127.0.0.1:{self.srv}\"\n"
                'username = "alice"\n'
                f"credential_ref = \"file:{pw}\"\n"
                f"socks5_listen = \"127.0.0.1:{self.socks}\"\n"
                f"http_connect_listen = \"127.0.0.1:{self.http}\"\n"
                "max_flows = 256\n"
                "connect_timeout_ms = 5000\n"
                'server_name = "localhost"\n'
                f"ca_file = \"{server_dir / 'test-ca.crt'}\"\n"
                'vpn_subnet = "10.100.0.0/24"\n'
                'gateway_ip = "10.100.0.1"\n'
                "mtu = 1400\n"
                "idle_timeout_ms = 300000\n"
                'allow_cidrs = ["10.100.0.1/32"]\n'
            )
            srv_log = self.tmp / "server.log"
            srv_log.write_text("")
            self.procs.append(subprocess.Popen(
                [server_bin, "serve", "--config", str(cfg)],
                stdout=srv_log.open("ab"), stderr=subprocess.STDOUT, env=env,
            ))
            self.logs["server"] = srv_log
            self.offsets["server"] = 0
            self._wait(self.srv, self.procs[-1], srv_log)
            cli_log = self.tmp / "client.log"
            cli_log.write_text("")
            self.procs.append(subprocess.Popen(
                [client_bin, "run", "--profile", str(prof)],
                stdout=cli_log.open("ab"), stderr=subprocess.STDOUT,
            ))
            self.logs["client"] = cli_log
            self.offsets["client"] = 0
            self._wait(self.socks, self.procs[-1], cli_log)
            self._wait(self.http, self.procs[-1], cli_log)
            self.front_pids = {"socks5": self.procs[-1].pid, "http": self.procs[-1].pid}
            self.server_pid = self.procs[0].pid
        else:
            wtmp = self.tmp / "wstp"
            wtmp.mkdir(exist_ok=True)
            for name in ("alice", "server", "bob"):
                subprocess.run([wstp_client, "genkey", "--out", str(wtmp / name)],
                               check=True, capture_output=True)
            subprocess.run([
                wstp_client, "admin-add-user", "--users", str(wtmp / "users.toml"),
                "--user", "alice", "--key", str(wtmp / "alice"), "--grant", "socks5-e1",
                "--allow-cidr", "127.0.0.0/8",
            ], check=True, capture_output=True)
            # The R22 load needs 16 concurrent client connections/sessions.
            # The generated user default is max_sessions = 4; raise the
            # per-user cap for this test-only users file (product default
            # unchanged) so the 10 MiB x 16 load is not rejected.
            users_path = wtmp / "users.toml"
            ut = users_path.read_text()
            ut = re.sub(r"max_sessions\s*=\s*\d+", "max_sessions = 64", ut)
            users_path.write_text(ut)
            env = os.environ.copy()
            env["RUST_LOG"] = "info,wstp-udp=debug"
            srv_log = self.tmp / "server.log"
            srv_log.write_text("")
            self.procs.append(subprocess.Popen(
                [wstp_e0, "serve", "--listen", f"127.0.0.1:{self.srv}",
                 "--transport", "both", "--mode", "relay",
                 "--users", str(wtmp / "users.toml"), "--key", str(wtmp / "server"),
                 "--queue-capacity", str(self.queue)],
                stdout=srv_log.open("ab"), stderr=subprocess.STDOUT, env=env,
            ))
            self.logs["server"] = srv_log
            self.offsets["server"] = 0
            self._wait(self.srv, self.procs[-1], srv_log)
            self.front_pids = {}
            for front, port in (("socks5", self.socks), ("http", self.http)):
                # wstp-client subcommand is "http-connect" (the harness uses
                # "http" as the logical front name for both transports).
                sub = "http-connect" if front == "http" else front
                log = self.tmp / f"front_{front}.log"
                log.write_text("")
                p = subprocess.Popen(
                    [wstp_client, sub, "--listen", f"127.0.0.1:{port}",
                     "--url", f"http://127.0.0.1:{self.srv}", "--transport", "ws",
                     "--key", str(wtmp / "alice"),
                     "--peer-spki", str(wtmp / "server.spki.der"),
                     "--queue-capacity", str(self.queue)],
                    stdout=log.open("ab"), stderr=subprocess.STDOUT, env=env,
                )
                self.procs.append(p)
                self.logs[front] = log
                self.offsets[front] = 0
                self._wait(port, p, log)
                self.front_pids[front] = p.pid
            self.server_pid = self.procs[0].pid

    def stop(self):
        for p in reversed(self.procs):
            if p.poll() is None:
                p.terminate()
        for p in self.procs:
            try:
                p.wait(timeout=3)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait(timeout=2)


def run_condition(args, transport, queue, int_front, load_front, loaded, outdir, limit_rate=0):
    tmp = Path(outdir) / f"run_{transport}_{queue}_{int_front}_{load_front}_{'loaded' if loaded else 'idle'}"
    if tmp.exists():
        shutil.rmtree(tmp)
    tmp.mkdir(parents=True)
    srv = free_port()
    socks = free_port()
    http = free_port()
    echo = free_port()
    load_port = free_port()
    load_dir = tmp / "load"
    load_dir.mkdir()
    load_file = load_dir / LOAD_NAME
    if not load_file.exists() or load_file.stat().st_size != args.load_size:
        with open(load_file, "wb") as f:
            remaining = args.load_size
            seed = 0
            while remaining > 0:
                chunk = min(1024 * 1024, remaining)
                # Write exactly `chunk` bytes (the previous slice could be
                # short, silently shrinking the 10 MiB load payload).
                pattern = f"seed={seed};".encode()
                reps = chunk // len(pattern) + 2
                f.write((pattern * reps)[:chunk])
                remaining -= chunk
                seed += 1
    echo_proc = subprocess.Popen(
        [sys.executable, str(ROOT / "tests/echo_line_server.py"), str(echo)],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    http_proc = subprocess.Popen(
        [sys.executable, "-m", "http.server", str(load_port), "--bind", "127.0.0.1",
         "--directory", str(load_dir)],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        wait_port(echo, echo_proc, tmp / "echo.log")
        wait_port(load_port, http_proc, tmp / "http.log")
        stack = Stack(tmp, transport, queue, srv, socks, http, echo, load_port)
        # Target address depends on transport: SSTP uses the virtual gateway,
        # WSTP relays on the host directly.
        if transport == "sstp":
            echo_dst = ("10.100.0.1", echo)
            load_url = f"http://10.100.0.1:{load_port}/{LOAD_NAME}"
        else:
            echo_dst = ("127.0.0.1", echo)
            load_url = f"http://127.0.0.1:{load_port}/{LOAD_NAME}"
        stack.start(
            args.client_bin, args.server_bin, args.qa_setup,
            args.wstp_client, args.wstp_e0,
            ROOT / "tests/echo_line_server.py", load_dir, args.load_size,
        )
        # Warm both fronts: cold first-flow setup is connection
        # establishment, not steady-state RTT; a warmup also catches a
        # front that is listening but not yet usable.
        for front, port in (("socks5", socks), ("http", http)):
            last_err = None
            for _ in range(100):
                try:
                    ws = open_front(front, "127.0.0.1", port,
                                    echo_dst[0], echo_dst[1])
                    ws.sendall(b"warmup 1 x\n")
                    recvn_line(ws, deadline=time.monotonic() + 5.0)
                    ws.close()
                    drop_buf(ws)
                    last_err = None
                    break
                except Exception as e:  # noqa: BLE001 - warmup retry
                    last_err = e
                    time.sleep(0.05)
            if last_err is not None:
                raise RuntimeError(f"warmup failed on {front}: {last_err}")
        sampler = Sampler([
            ("server", stack.server_pid),
            ("client", stack.front_pids.get(int_front)),
            ("front", stack.front_pids.get(int_front)),
        ])
        sampler.start()
        ready = threading.Event()
        done = threading.Event()
        load_result = {}
        load_error = threading.Event()
        load_thread = None
        if loaded:
            load_thread = threading.Thread(target=load_driver,
                args=(load_front, socks if load_front == "socks5" else http,
                      load_url, args.load_par, tmp / "loadout",
                      ready, done, load_result, load_error, limit_rate), daemon=True)
            (tmp / "loadout").mkdir(exist_ok=True)
            load_thread.start()
            if not ready.wait(15):
                raise RuntimeError("load readiness timeout")
            if load_error.is_set():
                raise RuntimeError(load_result.get("error", "load error"))
        else:
            time.sleep(0.2)
        recs, info = interactive(
            int_front, "127.0.0.1", socks if int_front == "socks5" else http,
            echo_dst[0], echo_dst[1],
            per_cell=args.per_cell,
            max_sec=args.idle_sec if not loaded else args.loaded_max_sec,
            min_samples=args.min_samples if loaded else 0,
            stop_event=done if loaded else None,
            idle_mode=not loaded,
        )
        sampler.stop_evt.set()
        sampler.join(timeout=3)
        summ = summarize(recs, info)
        summ["records"] = recs
        active_at = load_result.get("active_at")
        done_at = load_result.get("done_at")
        if loaded and active_at is not None and done_at is not None:
            overlap_recs = [r for r in recs
                            if active_at <= r.get("t_abs", 0) <= done_at]
            summ["overlap"] = summarize(overlap_recs, {
                "connect_time_ms": 0.0, "reconnects": 0,
                "duration_sec": max(0.0, done_at - active_at),
                "samples": len(overlap_recs),
                "warmup_ok": True, "warmup_rtt_ms": None,
            }) if overlap_recs else None
            summ["overlap_sec"] = max(0.0, done_at - active_at)
        else:
            summ["overlap"] = None
            summ["overlap_sec"] = None
        summ.update({
            "transport": transport,
            "queue": queue,
            "interactive_front": int_front,
            "load_front": load_front if loaded else None,
            "loaded": loaded,
            "load": load_result if loaded else {"active": False},
            "overlap_sec": load_result.get("wall_sec") if loaded else None,
            "resources": sampler.summary(),
        })
        # Allow load sessions to drop and log final counters, then stop the
        # stack so the final per-session snapshot is flushed before parsing.
        if loaded:
            done.wait(10)
        time.sleep(0.5)
        stack.stop()
        time.sleep(0.5)
        # Full/drop counters from the server log since condition start.
        full = parse_full_rate(stack.logs["server"], stack.offsets.get("server", 0))
        summ["full_rate"] = full
        (outdir / f"{transport}_{queue}_{int_front}_{load_front}_{'loaded' if loaded else 'idle'}.json").write_text(
            json.dumps(summ, indent=2)
        )
        print(json.dumps({
            "condition": f"{transport} q{queue} int={int_front} load={load_front if loaded else '-'} {'loaded' if loaded else 'idle'}",
            "samples": summ["samples"],
            "ok": summ["ok"],
            "timeouts": summ["timeouts_or_errors"],
            "integrity_ok": summ["integrity_ok"],
            "p50_ms": summ["p50_ms"], "p95_ms": summ["p95_ms"],
            "p99_ms": summ["p99_ms"], "max_ms": summ["max_ms"],
            "connect_ms": round(info["connect_time_ms"], 2),
            "load_mibs": round(load_result.get("throughput_mibs") or 0, 3),
            "load_wall_s": round(load_result.get("wall_sec") or 0, 2),
            "full": full.get("state"),
            "full_rate": full.get("full_rate"),
        }, ensure_ascii=False))
        return summ
    finally:
        try:
            stack.stop()
        except Exception:
            pass
        for p in (echo_proc, http_proc):
            if p.poll() is None:
                p.terminate()
        for p in (echo_proc, http_proc):
            try:
                p.wait(timeout=2)
            except subprocess.TimeoutExpired:
                p.kill()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--transport", required=True, choices=["sstp", "wstp"])
    ap.add_argument("--queue", type=int, required=True, choices=[64, 256, 512])
    ap.add_argument("--out-dir", required=True)
    ap.add_argument("--client-bin", required=True)
    ap.add_argument("--server-bin", required=True)
    ap.add_argument("--qa-setup", required=True)
    ap.add_argument("--wstp-client", required=True)
    ap.add_argument("--wstp-e0", required=True)
    ap.add_argument("--per-cell", type=int, default=8)
    ap.add_argument("--min-samples", type=int, default=40)
    ap.add_argument("--idle-sec", type=float, default=40.0)
    ap.add_argument("--loaded-max-sec", type=float, default=120.0)
    ap.add_argument("--load-size", type=int, default=10 * 1024 * 1024)
    ap.add_argument("--load-par", type=int, default=16)
    ap.add_argument("--load-rate-mibs", type=float, default=0.0,
                    help="aggregate load rate limit (MiB/s); 0 = unlimited. "
                         "Applied per curl as rate/load_par so the aggregate "
                         "load is extended for overlap sampling.")
    ap.add_argument("--quick", action="store_true")
    args = ap.parse_args()
    if args.quick:
        args.per_cell = min(args.per_cell, 2)
        args.idle_sec = min(args.idle_sec, 8.0)
        args.loaded_max_sec = min(args.loaded_max_sec, 30.0)
        args.load_par = min(args.load_par, 4)
        args.load_size = min(args.load_size, 1024 * 1024)
        args.min_samples = 10
    outdir = Path(args.out_dir)
    outdir.mkdir(parents=True, exist_ok=True)
    per_curl_bps = int(args.load_rate_mibs * 1024 * 1024 / args.load_par) if args.load_rate_mibs > 0 else 0
    combos = [
        ("socks5", "http"),
        ("http", "socks5"),
        ("socks5", "socks5"),
        ("http", "http"),
    ]
    results = []
    # Idle baselines for both fronts.
    for front in ("socks5", "http"):
        results.append(run_condition(args, args.transport, args.queue, front, front, False, outdir, 0))
    for int_front, load_front in combos:
        results.append(run_condition(args, args.transport, args.queue, int_front, load_front, True, outdir, per_curl_bps))
    bad = [r for r in results if not r["integrity_ok"]]
    summary = {
        "transport": args.transport,
        "queue": args.queue,
        "conditions": len(results),
        "integrity_failures": len(bad),
        "results": [
            {
                "interactive_front": r["interactive_front"],
                "load_front": r["load_front"],
                "loaded": r["loaded"],
                "samples": r["samples"],
                "timeouts": r["timeouts_or_errors"],
                "integrity_ok": r["integrity_ok"],
                "p50_ms": r["p50_ms"], "p95_ms": r["p95_ms"],
                "p99_ms": r["p99_ms"], "max_ms": r["max_ms"],
                "connect_ms": r["connect_time_ms"],
                "load_mibs": (r.get("load") or {}).get("throughput_mibs"),
                "full_rate": (r.get("full_rate") or {}).get("full_rate"),
                "full_state": (r.get("full_rate") or {}).get("state"),
            } for r in results
        ],
    }
    (outdir / f"summary_{args.transport}_{args.queue}.json").write_text(json.dumps(summary, indent=2))
    print(json.dumps(summary, ensure_ascii=False))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())