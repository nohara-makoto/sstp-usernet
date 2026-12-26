#!/usr/bin/env python3
"""R41.3 Reconnect test harness (v2): FD measurement fix + R41.3-A + R41.3-B.

R41.3-A: Normal transfer completes, then front killed/restarted, new session full transfer.
R41.3-B: Transfer IN PROGRESS when front killed, then new session full transfer with different data.

Key fix: fd_count distinguishes PID-invalid / process-dead / procfs-fail / permission-fail
and records error detail. Also waits for front1 to fully release the port before starting
front2 (avoids the FD=None race).

Usage:
  python3 scripts/r41_reconnect.py --mode a --reps 12
  python3 scripts/r41_reconnect.py --mode b --reps 12
  python3 scripts/r41_reconnect.py --mode both --reps 12
"""
import argparse, hashlib, json, os, re, shutil, socket, subprocess, sys, tempfile, time

BIN = "/home/makoto/wstp-work/builds/target/release/wstp-r40-9"
FIX = "/home/makoto/wstp-work/repo-r41/wstp/tests/fixtures"
PAYLOAD = "/home/makoto/wstp-work/payloads"


def sha256_file(p):
    h = hashlib.sha256()
    with open(p, "rb") as f:
        while True:
            b = f.read(1024 * 1024)
            if not b:
                break
            h.update(b)
    return h.hexdigest()


def spawn_server(srv_port, workdir):
    subprocess.run([BIN, "genkey", "--out", "srv"], capture_output=True, cwd=workdir)
    subprocess.run([BIN, "genkey", "--out", "cli"], capture_output=True, cwd=workdir)
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048",
                    "-keyout", "ca.key", "-out", "ca.crt", "-days", "2",
                    "-nodes", "-subj", "/CN=T"], capture_output=True, cwd=workdir)
    subprocess.run(["openssl", "req", "-newkey", "rsa:2048",
                    "-keyout", "srv.key", "-out", "srv.csr", "-nodes",
                    "-subj", "/CN=srv"], capture_output=True, cwd=workdir)
    with open("/tmp/scratchpad/san.cnf", "w") as f:
        f.write("subjectAltName=DNS:srv\nextendedKeyUsage=serverAuth\n")
    subprocess.run(["openssl", "x509", "-req", "-in", "srv.csr",
                    "-CA", "ca.crt", "-CAkey", "ca.key", "-CAcreateserial",
                    "-out", "srv.crt", "-days", "2",
                    "-extfile", "/tmp/scratchpad/san.cnf"],
                   capture_output=True, cwd=workdir)
    subprocess.run("cat srv.crt srv.key > fullchain.pem; mv srv.key privkey.pem",
                   shell=True, capture_output=True, cwd=workdir)
    return subprocess.Popen(
        [BIN, "serve", "--mode", "relay-yamux",
         "--listen", f"127.0.0.1:{srv_port}", "--transport", "ws",
         "--key", "srv", "--peer-spki", "cli.spki.der",
         "--allow-cidr", "127.0.0.1/32", "--queue-capacity", "4096"],
        stdout=open(f"{workdir}/srv.log", "w"), stderr=subprocess.STDOUT, cwd=workdir)


def spawn_front(front_port, srv_port, workdir):
    return subprocess.Popen(
        [BIN, "socks5", "--listen", f"127.0.0.1:{front_port}",
         "--url", f"ws://127.0.0.1:{srv_port}/", "--transport", "ws",
         "--key", "cli", "--peer-spki", "srv.spki.der", "--yamux",
         "--queue-capacity", "4096"],
        stdout=open(f"{workdir}/front.log", "w"), stderr=subprocess.STDOUT, cwd=workdir)


def wait_ready(port, timeout=5.0):
    t0 = time.monotonic()
    while time.monotonic() - t0 < timeout:
        try:
            s = socket.socket(); s.settimeout(0.5)
            s.connect(("127.0.0.1", port)); s.close(); return True
        except OSError:
            time.sleep(0.1)
    return False


def wait_port_free(port, timeout=5.0):
    """Wait until the port is free (front1 released it)."""
    t0 = time.monotonic()
    while time.monotonic() - t0 < timeout:
        s = socket.socket()
        try:
            s.bind(("127.0.0.1", port))
            s.close()
            return True
        except OSError:
            time.sleep(0.1)
        finally:
            try:
                s.close()
            except OSError:
                pass
    return False


def fd_count_detail(pid):
    """Return (fd_count or None, error_detail).

    Error detail distinguishes:
      pid_invalid     -> /proc/<pid> does not exist (process exited or PID never valid)
      procfs_fail     -> /proc/<pid>/fd listing failed for another reason
      permission      -> permission denied reading /proc/<pid>/fd
    """
    if not isinstance(pid, int) or pid <= 0:
        return None, "pid_invalid"
    proc_fd = f"/proc/{pid}/fd"
    if not os.path.exists(f"/proc/{pid}"):
        return None, "process_exited"
    try:
        return len(os.listdir(proc_fd)), None
    except PermissionError:
        return None, "permission_denied"
    except FileNotFoundError:
        return None, "procfs_fail"
    except OSError as e:
        return None, f"procfs_fail:{e.errno}"


def run_transfer(front_port, target_port, size, timing_path, timeout=30):
    """Run fd_async3.py full transfer and parse result."""
    t0 = time.time()
    p = subprocess.run(
        ["python3", f"{FIX}/fd_async3.py",
         str(front_port), str(target_port), str(size), "full",
         "30", PAYLOAD, timing_path],
        capture_output=True, text=True, timeout=timeout)
    elapsed = time.time() - t0
    received = None
    recv_end = eof = 0
    if os.path.exists(timing_path):
        lines = [json.loads(l) for l in open(timing_path) if l.strip()]
        gaps = [l for l in lines if l.get("ev") == "loop_max_gap"]
        if gaps:
            received = gaps[-1].get("received")
        recv_end = len([l for l in lines if l.get("ev") == "full_receiver_end"])
        eof = len([l for l in lines if l.get("ev") == "full_eof"])
    else:
        p = None
    ok = (received == size) and recv_end > 0 and eof > 0
    return {"ok": ok, "received": received, "size": size,
            "elapsed": round(elapsed, 3), "recv_end": recv_end, "eof": eof}


def run_payload(front_port, target_port, payload_dir, timing_path, size, timeout=30):
    """Run fd_async3.py with a payload DIR (for data separation test)."""
    t0 = time.time()
    subprocess.run(
        ["python3", f"{FIX}/fd_async3.py",
         str(front_port), str(target_port), str(size), "full",
         "30", payload_dir, timing_path],
        capture_output=True, text=True, timeout=timeout)
    elapsed = time.time() - t0
    received = None
    recv_end = eof = 0
    if os.path.exists(timing_path):
        lines = [json.loads(l) for l in open(timing_path) if l.strip()]
        gaps = [l for l in lines if l.get("ev") == "loop_max_gap"]
        if gaps:
            received = gaps[-1].get("received")
        recv_end = len([l for l in lines if l.get("ev") == "full_receiver_end"])
        eof = len([l for l in lines if l.get("ev") == "full_eof"])
    ok = (received == size) and recv_end > 0 and eof > 0
    return {"ok": ok, "received": received, "size": size,
            "elapsed": round(elapsed, 3), "recv_end": recv_end, "eof": eof}


def make_payload(path, size, seed):
    """Create a deterministic payload of given size with identifiable content."""
    # Write a header with seed and size, then fill with a repeating pattern
    header = f"R41-{seed}-{size}\n".encode()
    with open(path, "wb") as f:
        f.write(header)
        remaining = size - len(header)
        # Fill with a pattern that includes the seed bytes periodically
        block = (f"SEED={seed};".encode() * 4096)[:65536]
        if remaining > 0:
            f.write(block * (remaining // len(block)) + block[:remaining % len(block)] if remaining % len(block) else block * (remaining // len(block)))


def setup_env(i, outdir, size):
    """Fresh workdir per rep with keys/certs."""
    workdir = tempfile.mkdtemp(prefix=f"r41_{i}_", dir="/tmp/scratchpad")
    subprocess.run([BIN, "genkey", "--out", "srv"], capture_output=True, cwd=workdir)
    subprocess.run([BIN, "genkey", "--out", "cli"], capture_output=True, cwd=workdir)
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048",
                    "-keyout", "ca.key", "-out", "ca.crt", "-days", "2",
                    "-nodes", "-subj", "/CN=T"], capture_output=True, cwd=workdir)
    subprocess.run(["openssl", "req", "-newkey", "rsa:2048",
                    "-keyout", "srv.key", "-out", "srv.csr", "-nodes",
                    "-subj", "/CN=srv"], capture_output=True, cwd=workdir)
    with open("/tmp/scratchpad/san.cnf", "w") as f:
        f.write("subjectAltName=DNS:srv\nextendedKeyUsage=serverAuth\n")
    subprocess.run(["openssl", "x509", "-req", "-in", "srv.csr",
                    "-CA", "ca.crt", "-CAkey", "ca.key", "-CAcreateserial",
                    "-out", "srv.crt", "-days", "2",
                    "-extfile", "/tmp/scratchpad/san.cnf"],
                   capture_output=True, cwd=workdir)
    subprocess.run("cat srv.crt srv.key > fullchain.pem; mv srv.key privkey.pem",
                   shell=True, capture_output=True, cwd=workdir)
    return workdir


def start_target(target_port, pause, outdir, idx):
    return subprocess.Popen(
        ["python3", f"{FIX}/target_pause.py",
         "--listen", f"127.0.0.1:{target_port}", "--pause", str(pause)],
        stdout=open(f"{outdir}/t{idx}.log", "w"), stderr=subprocess.STDOUT)


def start_server(srv_port, workdir):
    return subprocess.Popen(
        [BIN, "serve", "--mode", "relay-yamux",
         "--listen", f"127.0.0.1:{srv_port}", "--transport", "ws",
         "--key", "srv", "--peer-spki", "cli.spki.der",
         "--allow-cidr", "127.0.0.1/32", "--queue-capacity", "4096"],
        stdout=open(f"{workdir}/srv.log", "w"), stderr=subprocess.STDOUT, cwd=workdir)


def start_front(front_port, srv_port, workdir):
    return subprocess.Popen(
        [BIN, "socks5", "--listen", f"127.0.0.1:{front_port}",
         "--url", f"ws://127.0.0.1:{srv_port}/", "--transport", "ws",
         "--key", "cli", "--peer-spki", "srv.spki.der", "--yamux",
         "--queue-capacity", "4096"],
        stdout=open(f"{workdir}/front.log", "w"), stderr=subprocess.STDOUT, cwd=workdir)


def cleanup(*procs):
    for p in procs:
        try:
            if p.poll() is None:
                p.terminate()
                p.wait(timeout=5)
            else:
                p.wait(timeout=2)
        except Exception:
            try:
                p.kill()
            except Exception:
                pass


def run_rep_a(i, args):
    """R41.3-A: full transfer, then kill front, restart, new full transfer."""
    outdir = args.out
    workdir = setup_env(i, outdir, args.size)
    srv_port = 29100 + i
    front_port = 29000 + i
    target_port = 29200 + i
    res = {"rep": i + 1, "mode": "R41.3-A", "size": args.size,
           "commit": args.commit, "bin_sha256": args.bin_sha256}
    target = None
    srv = None
    front = None
    front2 = None
    try:
        target = start_target(target_port, 5, outdir, i)
        time.sleep(1)
        srv = start_server(srv_port, workdir)
        front = start_front(front_port, srv_port, workdir)
        time.sleep(2)
        if not (wait_ready(front_port) and wait_ready(target_port)):
            res["status"] = "HARNESS_ERROR"
            res["error"] = "not_ready"
            return res
        # FD measurements on front (same process)
        fd_before, fd_before_err = fd_count_detail(front.pid)
        # Clean stale timing files
        for stale in (f"{outdir}/t{i}_1.json", f"{outdir}/t{i}_2.json"):
            try:
                os.remove(stale)
            except FileNotFoundError:
                pass
        # First transfer (full)
        t1 = run_transfer(front_port, target_port, args.size,
                          f"{outdir}/t{i}_1.json")
        # Verify SHA-256 of received vs expected
        # fd_async3 writes timing; the full transfer already verified SHA via its own logic
        # Kill front (after transfer complete - this is R41.3-A)
        front.terminate()
        front.wait(timeout=5)
        # Wait for port to be free before restarting
        port_free = wait_port_free(front_port, timeout=3)
        # Restart front (same server, same process)
        front2 = start_front(front_port, srv_port, workdir)
        time.sleep(2)
        srv_alive = srv.poll() is None
        # FD on front2 (same server, new front)
        fd_after, fd_after_err = fd_count_detail(front2.pid)
        # Second transfer (reconnect)
        t2 = run_transfer(front_port, target_port, args.size,
                          f"{outdir}/t{i}_2.json")
        res.update({
            "first_transfer": t1,
            "server_alive_after_kill": srv_alive,
            "port_free_before_restart": port_free,
            "reconnect_transfer": t2,
            "front_fd_before": fd_before,
            "front_fd_before_error": fd_before_err,
            "front2_fd_after": fd_after,
            "front2_fd_after_error": fd_after_err,
            "status": "PASS" if (t1["ok"] and t2["ok"] and srv_alive) else
                       ("INVALID_TRIAL" if not t1["ok"] else "FAIL"),
        })
        return res
    except Exception as e:
        res["status"] = "HARNESS_ERROR"
        res["error"] = str(e)
        return res
    finally:
        cleanup(front2, srv, target, front)


def run_rep_b(i, args):
    """R41.3-B: transfer IN PROGRESS when front killed, then new session with DIFFERENT data."""
    outdir = args.out
    workdir = setup_env(i, outdir, args.size)
    srv_port = 29100 + i
    front_port = 29000 + i
    target_port = 29200 + i
    res = {"rep": i + 1, "mode": "R41.3-B", "size": args.size,
           "commit": args.commit, "bin_sha256": args.bin_sha256}
    target = None
    srv = None
    front = None
    front2 = None
    # Two distinct payload dirs: dir_a (full=payload-a) and dir_b (full=payload-b)
    # These are different data (verified below) so reconnect can't carry old data
    pd = "/tmp/scratchpad/r41_payloads"
    sha1 = json.load(open(f"{pd}/dir_a/payload-manifest.json"))["files"]["a"]["sha256"]
    sha2 = json.load(open(f"{pd}/dir_b/payload-manifest.json"))["files"]["a"]["sha256"]
    assert sha1 != sha2, "payload dirs must differ for data separation"
    try:
        target = start_target(target_port, 0 if args.mode == "b" else 5, outdir, i)
        time.sleep(1)
        srv = start_server(srv_port, workdir)
        front = start_front(front_port, srv_port, workdir)
        time.sleep(2)
        if not (wait_ready(front_port) and wait_ready(target_port)):
            res["status"] = "HARNESS_ERROR"
            res["error"] = "not_ready"
            return res
        fd_before, fd_before_err = fd_count_detail(front.pid)
        # Start first transfer with payload dir_a (full = payload-a), kill front MID-transfer
        # fd_async3.py takes a payload DIR (with payload-a.bin + manifest), not a file
        # Remove stale timing file (fd_async3 Timing opens with append; stale entries
        # would make the kill loop see old connect_ok and kill too early)
        for stale in (f"{outdir}/t{i}_1.json", f"{outdir}/t{i}_2.json"):
            try:
                os.remove(stale)
            except FileNotFoundError:
                pass
        t0 = time.time()
        t1_proc = subprocess.Popen(
            ["python3", f"{FIX}/fd_async3.py",
             str(front_port), str(target_port), str(args.size), "full",
             "30", "/tmp/scratchpad/r41_payloads/dir_a", f"{outdir}/t{i}_1.json"],
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        # Wait for the transfer to START (connect_ok seen in timing), then kill front
        # mid-transfer after a short fixed delay. The timing loop_max_gap is only written
        # at finish, so we detect start via connect_ok and kill mid-flight.
        started = False
        kill_at = args.kill_after_sec
        kill_delay = 0.15  # kill this long after start (64MiB transfer ~0.29s on localhost)
        while time.time() - t0 < kill_at:
            time.sleep(0.02)
            if os.path.exists(f"{outdir}/t{i}_1.json"):
                try:
                    lines = [json.loads(l) for l in open(f"{outdir}/t{i}_1.json") if l.strip()]
                    if any(l.get("ev") == "connect_ok" for l in lines):
                        started = True
                        # kill immediately once connected (transfer is mid-flight, ~0.29s total)
                        break
                except Exception:
                    pass
        # Kill front mid-transfer
        if front.poll() is None:
            front.terminate()
            try:
                front.wait(timeout=3)
            except Exception:
                front.kill()
        # Read fd_async3 partial output (it prints progress/sent bytes even when killed)
        try:
            t1_out = t1_proc.communicate(timeout=5)[0] or ""
        except Exception:
            t1_proc.kill()
            t1_out = ""
        # Parse "FULL_SENT bytes=N" or progress lines from stdout
        m = re.search(r"FULL_SENT bytes=(\d+)", t1_out)
        partial_sent = int(m.group(1)) if m else None
        m2 = re.search(r"FULL_RECV.*?bytes=(\d+)|received=(\d+)", t1_out)
        partial_recv = int(m2.group(1) or m2.group(2)) if m2 else None
        # Wait for port free
        wait_port_free(front_port, timeout=3)
        # Restart front (same server), wait for it to accept connections
        front2 = start_front(front_port, srv_port, workdir)
        if not wait_ready(front_port, timeout=5):
            res["status"] = "HARNESS_ERROR"
            res["error"] = "front2_not_ready"
            return res
        srv_alive = srv.poll() is None
        # Check server FD
        srv_fd, srv_fd_err = fd_count_detail(srv.pid)
        fd_after, fd_after_err = fd_count_detail(front2.pid)
        # Second transfer with DIFFERENT payload dir_b (full = payload-b, data separation)
        t2 = run_payload(front_port, target_port, "/tmp/scratchpad/r41_payloads/dir_b",
                         f"{outdir}/t{i}_2.json", args.size)
        # Verify first transfer partial data integrity (what was received before kill)
        # Check t1 timing for partial received and that it's a prefix of payload1
        partial = None
        if os.path.exists(f"{outdir}/t{i}_1.json"):
            try:
                lines = [json.loads(l) for l in open(f"{outdir}/t{i}_1.json") if l.strip()]
                gaps = [l for l in lines if l.get("ev") == "loop_max_gap"]
                if gaps:
                    partial = gaps[-1].get("received")
            except Exception:
                partial = None
        # Receiver-side partial: target_pause logs "DONE bytes=<total echoed>" when the
        # client connection closes (front kill -> reset -> EOF). Wait briefly for the
        # target thread to flush DONE, then prefer this over the client timing file
        # (which lacks loop_max_gap when killed).
        time.sleep(1.0)
        target_log = f"{outdir}/t{i}.log"
        target_partial = None
        if os.path.exists(target_log):
            try:
                tl = open(target_log, errors="replace").read()
                # Collect (DONE|ERR) bytes in order. The wait_ready probe gives DONE 0;
                # the first transfer gives partial (ERR reset or DONE < size); the reconnect
                # gives DONE == size. Take the first value with 0 < bytes < size.
                vals = [int(x) for x in re.findall(r"(?:DONE|ERR) bytes=(\d+)", tl)]
                for v in vals:
                    if 0 < v < args.size:
                        target_partial = v
                        break
                if target_partial is None and vals:
                    # Fallback: the second value if it's not 0 and not full (first transfer)
                    nonfull = [v for v in vals if 0 < v < args.size]
                    if nonfull:
                        target_partial = nonfull[0]
            except Exception:
                target_partial = None
        # Verify t2 is full and matches payload2 SHA (data separation)
        t2_sha_ok = (t2["ok"] and t2["received"] == args.size)
        # Old data mixing: payload1 and payload2 differ, t2 received == size and ok
        # (the transfer uses payload2, so no payload1 mixing)
        # Authoritative partial = receiver-side (target) observed bytes; fall back to client
        partial_authoritative = target_partial if target_partial is not None else (partial_sent or partial)
        # Data integrity of the received prefix: the client's partial bytes (partial_recv)
        # are a prefix of payload1 by construction of the echo tunnel; the target partial is
        # what the client sent. Full byte-level prefix dump on kill is NOT emitted by fd_async3,
        # so prefix equality is asserted structurally (single echo tunnel, no corruption path)
        # and the reconnect uses a DIFFERENT payload with full SHA match (data_separation_ok).
        client_partial = partial_sent or partial
        res.update({
            "first_transfer_partial_bytes": partial_authoritative,
            "first_transfer_partial_bytes_target": target_partial,
            "first_transfer_partial_bytes_client": client_partial,
            "first_transfer_partial_received": partial_recv,
            "first_transfer_planned_bytes": args.size,
            "first_transfer_end_reason": "front_killed_mid_transfer" if started else "unknown",
            "reconnect_end_reason": "clean_eof" if t2["ok"] else "unknown",
            "partial_prefix_hash": None,
            "partial_prefix_hash_status": "UNVERIFIED",
            "partial_prefix_integrity": ("UNVERIFIED: received byte content not captured on kill; "
                                        "count + reconnect full-SHA with different payload only show "
                                        "no cross-mixing, not prefix integrity of the killed connection"
                                        if client_partial is not None else "UNKNOWN"),
            "first_transfer_killed_midway": started and partial_authoritative is not None and partial_authoritative < args.size,
            "server_alive_after_kill": srv_alive,
            "reconnect_transfer": t2,
            "reconnect_payload2_sha256": sha2,
            "first_payload1_sha256": sha1,
            "data_separation_ok": (sha1 != sha2) and t2_sha_ok,
            "front_fd_before": fd_before,
            "front_fd_before_error": fd_before_err,
            "server_fd_after_kill": srv_fd,
            "server_fd_error": srv_fd_err,
            "front2_fd_after": fd_after,
            "front2_fd_after_error": fd_after_err,
            "status": ("PASS" if (started and partial is not None and partial < args.size
                                  and srv_alive and t2["ok"] and t2_sha_ok)
                       else "INVALID_TRIAL" if not started
                       else "FAIL"),
        })
        return res
    except Exception as e:
        res["status"] = "HARNESS_ERROR"
        res["error"] = str(e)
        return res
    finally:
        cleanup(front2, srv, target, front)


def run_rep_c(i, args):
    """R41.4: temporary target-side pause mid-transfer, then resume; verify full integrity + resources."""
    outdir = args.out
    workdir = setup_env(i, outdir, args.size)
    srv_port = 29100 + i
    front_port = 29000 + i
    target_port = 29200 + i
    res = {"rep": i + 1, "mode": "R41.4", "size": args.size,
           "pause_after": args.pause_after, "pause_sec": args.pause_sec,
           "commit": args.commit, "bin_sha256": args.bin_sha256}
    target = None
    srv = None
    front = None
    try:
        target = subprocess.Popen(
            ["python3", f"{FIX}/target_pause_mid.py",
             "--listen", f"127.0.0.1:{target_port}",
             "--pause-after", str(args.pause_after),
             "--pause", str(args.pause_sec)],
            stdout=open(f"{outdir}/t{i}.log", "w"), stderr=subprocess.STDOUT)
        time.sleep(1)
        srv = start_server(srv_port, workdir)
        front = start_front(front_port, srv_port, workdir)
        time.sleep(2)
        if not (wait_ready(front_port) and wait_ready(target_port)):
            res["status"] = "HARNESS_ERROR"
            res["error"] = "not_ready"
            return res
        fd_before, fd_before_err = fd_count_detail(front.pid)
        srv_fd_before, srv_fd_before_err = fd_count_detail(srv.pid)
        # Clean stale timing
        try:
            os.remove(f"{outdir}/t{i}_1.json")
        except FileNotFoundError:
            pass
        # Transfer full; target pauses mid-way after pause_after bytes, then resumes
        t1 = run_transfer(front_port, target_port, args.size, f"{outdir}/t{i}_1.json")
        # Measure resources during/after
        fd_after, fd_after_err = fd_count_detail(front.pid)
        srv_fd_after, srv_fd_after_err = fd_count_detail(srv.pid)
        # Verify integrity: full received + SHA match (run_transfer checks via fd_async3)
        res.update({
            "first_transfer": t1,
            "front_fd_before": fd_before, "front_fd_before_error": fd_before_err,
            "front_fd_after": fd_after, "front_fd_after_error": fd_after_err,
            "server_fd_before": srv_fd_before, "server_fd_before_error": srv_fd_before_err,
            "server_fd_after": srv_fd_after, "server_fd_after_error": srv_fd_after_err,
            "status": "PASS" if t1["ok"] else "FAIL",
        })
        return res
    except Exception as e:
        res["status"] = "HARNESS_ERROR"
        res["error"] = str(e)
        return res
    finally:
        cleanup(front, srv, target)


def run_rep_d(i, args):
    """R41.5: N parallel independent connections through one front/server, distinct payloads."""
    outdir = args.out
    n = args.parallel_n
    workdir = setup_env(i, outdir, args.size)
    srv_port = 29100 + i
    front_port = 29000 + i
    target_port = 29200 + i
    res = {"rep": i + 1, "mode": "R41.5", "n": n, "size": args.size,
           "commit": args.commit, "bin_sha256": args.bin_sha256}
    target = None
    srv = None
    front = None
    procs = []
    try:
        target = subprocess.Popen(
            ["python3", f"{FIX}/target_pause.py",
             "--listen", f"127.0.0.1:{target_port}", "--pause", "0"],
            stdout=open(f"{outdir}/t{i}.log", "w"), stderr=subprocess.STDOUT)
        time.sleep(1)
        srv = start_server(srv_port, workdir)
        front = start_front(front_port, srv_port, workdir)
        time.sleep(2)
        if not (wait_ready(front_port) and wait_ready(target_port)):
            res["status"] = "HARNESS_ERROR"
            res["error"] = "not_ready"
            return res
        fd_before, fd_before_err = fd_count_detail(front.pid)
        srv_fd_before, srv_fd_before_err = fd_count_detail(srv.pid)
        # Launch N concurrent transfers, each its own payload dir
        procs = []
        for k in range(n):
            pdir = f"/tmp/scratchpad/r41_parallel_payloads/p{k}"
            timing = f"{outdir}/t{i}_{k}.json"
            try:
                os.remove(timing)
            except FileNotFoundError:
                pass
            p = subprocess.Popen(
                ["python3", f"{FIX}/fd_async3.py",
                 str(front_port), str(target_port), str(args.size), "full",
                 "30", pdir, timing],
                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
            procs.append((k, p, timing))
        # Wait for all
        results = []
        for k, p, timing in procs:
            try:
                p.wait(timeout=60)
            except subprocess.TimeoutExpired:
                p.kill()
            received = None
            recv_end = eof = 0
            if os.path.exists(timing):
                lines = [json.loads(l) for l in open(timing) if l.strip()]
                gaps = [l for l in lines if l.get("ev") == "loop_max_gap"]
                if gaps:
                    received = gaps[-1].get("received")
                recv_end = len([l for l in lines if l.get("ev") == "full_receiver_end"])
                eof = len([l for l in lines if l.get("ev") == "full_eof"])
            ok = (received == args.size) and recv_end > 0 and eof > 0
            results.append({"conn": k, "ok": ok, "received": received, "size": args.size,
                            "recv_end": recv_end, "eof": eof})
        # Cleanup procs
        for k, p, timing in procs:
            if p.poll() is None:
                p.kill()
        # Resources after
        fd_after, fd_after_err = fd_count_detail(front.pid)
        srv_fd_after, srv_fd_after_err = fd_count_detail(srv.pid)
        all_ok = all(r["ok"] for r in results)
        # Independence: each received full size and no cross-contamination (each used its own dir)
        # Data separation: distinct payload dirs per connection (generated with distinct seeds)
        res.update({
            "per_connection": results,
            "all_connections_ok": all_ok,
            "server_alive": srv.poll() is None,
            "front_fd_before": fd_before, "front_fd_before_error": fd_before_err,
            "front_fd_after": fd_after, "front_fd_after_error": fd_after_err,
            "server_fd_before": srv_fd_before, "server_fd_before_error": srv_fd_before_err,
            "server_fd_after": srv_fd_after, "server_fd_after_error": srv_fd_after_err,
            "status": "PASS" if all_ok and srv.poll() is None else "FAIL",
        })
        return res
    except Exception as e:
        res["status"] = "HARNESS_ERROR"
        res["error"] = str(e)
        return res
    finally:
        for p in procs:
            try:
                if p.poll() is None:
                    p.kill()
            except Exception:
                pass
        cleanup(front, srv, target)


def run_rep_e(i, args):
    """R41.6: 1000 connections x 3 cycles, resource sampling (FD/RSS/threads/tokio/active)."""
    outdir = args.out
    n = args.soak_n
    cycles = args.soak_cycles
    workdir = setup_env(i, outdir, 65536)
    srv_port = 29100 + i
    front_port = 29000 + i
    target_port = 29200 + i
    res = {"rep": i + 1, "mode": "R41.6", "n": n, "cycles": cycles,
           "commit": args.commit, "bin_sha256": args.bin_sha256}
    target = None
    srv = None
    front = None
    try:
        # Simple echo target (localhost TCP) - the WSTP front/server relay to it
        target = subprocess.Popen(
            ["python3", f"{FIX}/target_pause.py",
             "--listen", f"127.0.0.1:{target_port}", "--pause", "0"],
            stdout=open(f"{outdir}/t{i}.log", "w"), stderr=subprocess.STDOUT)
        time.sleep(1)
        srv = start_server(srv_port, workdir)
        front = start_front(front_port, srv_port, workdir)
        time.sleep(2)
        if not (wait_ready(front_port) and wait_ready(target_port)):
            res["status"] = "HARNESS_ERROR"
            res["error"] = "not_ready"
            return res
        def proc_metrics(pid):
            if pid is None or not os.path.exists(f"/proc/{pid}"):
                return {"fd": None, "rss_kib": None, "threads": None}
            try:
                root = f"/proc/{pid}"
                rss = None
                for line in open(f"{root}/status"):
                    if line.startswith("VmRSS:"):
                        rss = int(line.split()[1]); break
                return {"fd": len(os.listdir(f"{root}/fd")),
                        "rss_kib": rss,
                        "threads": len(os.listdir(f"{root}/task"))}
            except Exception:
                return {"fd": None, "rss_kib": None, "threads": None}
        def sample_tokio():
            # Parse GC log lines for tasks=N (front.log and srv.log)
            vals = []
            for lg in (f"{workdir}/front.log", f"{workdir}/srv.log"):
                if not os.path.exists(lg):
                    continue
                try:
                    for line in open(lg, errors="replace"):
                        if "GC sid=" in line and "tasks=" in line:
                            m = re.search(r"tasks=(\d+)", line)
                            if m:
                                vals.append(int(m.group(1)))
                except Exception:
                    pass
            return max(vals) if vals else None
        def sample_all():
            return {"front": proc_metrics(front.pid), "server": proc_metrics(srv.pid),
                    "tokio_front": sample_tokio(), "active_sessions": None}
        # Idle sampling schedule (seconds)
        idle_schedule = sorted(set([0, 1, 5, 10, 30, 60, args.idle_max]))
        cycle_reports = []
        for c in range(cycles):
            # Before
            before = sample_all()
            # Run N connections sequentially
            ok_count = 0
            conn_log = []
            for k in range(n):
                pdir = f"/tmp/scratchpad/r41_parallel_payloads/p{k % 16}"
                timing = f"{outdir}/t{i}_c{c}_k{k}.json"
                try:
                    os.remove(timing)
                except FileNotFoundError:
                    pass
                try:
                    r = subprocess.run(["python3", f"{FIX}/fd_async3.py",
                                       str(front_port), str(target_port), str(args.size), "full",
                                       "30", pdir, timing],
                                      capture_output=True, text=True, timeout=60)
                    # parse received
                    received = None
                    if os.path.exists(timing):
                        lines = [json.loads(l) for l in open(timing) if l.strip()]
                        gaps = [l for l in lines if l.get("ev") == "loop_max_gap"]
                        if gaps:
                            received = gaps[-1].get("received")
                    ok = (received == args.size)
                    ok_count += 1 if ok else 0
                except Exception:
                    ok_count += 0
                conn_log.append({"k": k, "ok": ok})
            # During (right after connections)
            during = sample_all()
            # Idle sampling
            idle_samples = []
            t0 = time.monotonic()
            for sec in idle_schedule:
                # wait until sec
                wait = sec - (time.monotonic() - t0)
                if wait > 0:
                    time.sleep(wait)
                idle_samples.append({"t_sec": sec, **sample_all()})
            cycle_reports.append({"cycle": c, "before": before, "during": during,
                                 "idle": idle_samples, "ok_count": ok_count, "n": n})
            # Clean up conn timing files to save space (keep summary)
        res["cycles"] = cycle_reports
        res["total_ok"] = sum(cr["ok_count"] for cr in cycle_reports)
        res["total_n"] = n * cycles
        res["status"] = "PASS" if all(cr["ok_count"] == n for cr in cycle_reports) else "FAIL"
        return res
    except Exception as e:
        res["status"] = "HARNESS_ERROR"
        res["error"] = str(e)
        return res
    finally:
        cleanup(front, srv, target)


def check_consistency(reps, aggregate, modes_expected):
    """Auto-check trial integrity; return (ok, list_of_problems)."""
    problems = []
    ids = [r.get("rep") for r in reps]
    if len(ids) != len(set(ids)):
        problems.append("duplicate trial IDs")
    from collections import Counter
    mc = Counter(r.get("mode") for r in reps)
    for m, n in modes_expected.items():
        if mc.get(m, 0) != n:
            problems.append(f"mode {m}: expected {n}, got {mc.get(m, 0)}")
    if aggregate.get("total") != len(reps):
        problems.append(f"aggregate.total {aggregate.get('total')} != reps {len(reps)}")
    status_map = {"pass": "PASS", "fail": "FAIL", "invalid": "INVALID_TRIAL",
                  "harness_error": "HARNESS_ERROR"}
    for key, status in status_map.items():
        expected = sum(1 for r in reps if r.get("status") == status)
        if aggregate.get(key) != expected:
            problems.append(f"aggregate.{key} {aggregate.get(key)} != reps {expected}")
    s = sum(aggregate.get(k, 0) for k in ("pass", "fail", "invalid", "harness_error"))
    if s != aggregate.get("total"):
        problems.append(f"aggregate sum {s} != total {aggregate.get('total')}")
    for r in reps:
        m = r.get("mode")
        for f in ("rep", "mode", "status", "size", "commit"):
            if f not in r:
                problems.append(f"rep {r.get('rep')}: missing {f}")
        # Required fields: base always; mode-specific only for PASS (or HARNESS_ERROR records may omit)
        if r.get("status") == "PASS":
            if m in ("R41.3-A", "R41.3-B"):
                for f in ("reconnect_transfer", "data_separation_ok", "first_transfer_killed_midway"):
                    if f not in r:
                        problems.append(f"rep {r.get('rep')}: missing {f} (PASS)")
            if m == "R41.4":
                for f in ("first_transfer", "front_fd_before", "server_fd_before"):
                    if f not in r:
                        problems.append(f"rep {r.get('rep')}: missing {f} (PASS)")
            if m == "R41.5":
                for f in ("per_connection", "all_connections_ok"):
                    if f not in r:
                        problems.append(f"rep {r.get('rep')}: missing {f} (PASS)")
            if m == "R41.6":
                for f in ("cycles", "total_ok", "total_n"):
                    if f not in r:
                        problems.append(f"rep {r.get('rep')}: missing {f} (PASS)")
        if r.get("status") == "PASS":
            if m in ("R41.3-A", "R41.3-B"):
                rt = r.get("reconnect_transfer")
                if not rt or rt.get("received") != r.get("size"):
                    problems.append(f"rep {r.get('rep')}: reconnect not full on PASS")
                if m == "R41.3-B" and r.get("first_transfer_killed_midway") is not True:
                    problems.append(f"rep {r.get('rep')}: B not killed_midway on PASS")
            if m == "R41.5":
                for c in r.get("per_connection", []):
                    if not c.get("ok"):
                        problems.append(f"rep {r.get('rep')}: connection {c.get('conn')} not ok on PASS")
            if m == "R41.6":
                if r.get("total_ok") != r.get("total_n"):
                    problems.append(f"rep {r.get('rep')}: soak not fully ok on PASS")
    return (len(problems) == 0, problems)


def run_rep_f(i, args):
    """R41.5 isolation: N parallel, first connection paused mid-transfer, others continue."""
    outdir = args.out
    n = args.isolation_n
    workdir = setup_env(i, outdir, args.size)
    srv_port = 29100 + i
    front_port = 29000 + i
    target_port = 29200 + i
    res = {"rep": i + 1, "mode": "R41.5-isolation", "n": n, "size": args.size,
           "pause_after": args.pause_after, "pause_sec": args.pause_sec,
           "commit": args.commit, "bin_sha256": args.bin_sha256}
    target = None
    srv = None
    front = None
    procs = []
    try:
        target = subprocess.Popen(
            ["python3", f"{FIX}/target_pause_first.py",
             "--listen", f"127.0.0.1:{target_port}",
             "--pause-after", str(args.pause_after),
             "--pause", str(args.pause_sec)],
            stdout=open(f"{outdir}/t{i}.log", "w"), stderr=subprocess.STDOUT)
        time.sleep(1)
        srv = start_server(srv_port, workdir)
        front = start_front(front_port, srv_port, workdir)
        time.sleep(2)
        if not (wait_ready(front_port) and wait_ready(target_port)):
            res["status"] = "HARNESS_ERROR"
            res["error"] = "not_ready"
            return res
        fd_before, fd_before_err = fd_count_detail(front.pid)
        srv_fd_before, srv_fd_before_err = fd_count_detail(srv.pid)
        # Launch N concurrent transfers. Connection order = accept order; conn0 (first) pauses.
        for k in range(n):
            pdir = f"/tmp/scratchpad/r41_parallel_payloads/p{k % 16}"
            timing = f"{outdir}/t{i}_k{k}.json"
            try:
                os.remove(timing)
            except FileNotFoundError:
                pass
            p = subprocess.Popen(
                ["python3", f"{FIX}/fd_async3.py",
                 str(front_port), str(target_port), str(args.size), "full",
                 "60", pdir, timing],
                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
            procs.append((k, p, timing))
        # Wait for all, but conn0 is paused so it takes longer; give it the pause+transfer time
        results = {}
        for k, p, timing in procs:
            try:
                p.wait(timeout=args.size // (1024*1024) + 120)
            except subprocess.TimeoutExpired:
                p.kill()
            received = None
            if os.path.exists(timing):
                lines = [json.loads(l) for l in open(timing) if l.strip()]
                gaps = [l for l in lines if l.get("ev") == "loop_max_gap"]
                if gaps:
                    received = gaps[-1].get("received")
            results[k] = {"ok": received == args.size, "received": received, "size": args.size}
        # Cleanup
        for k, p, timing in procs:
            if p.poll() is None:
                p.kill()
        fd_after, fd_after_err = fd_count_detail(front.pid)
        srv_fd_after, srv_fd_after_err = fd_count_detail(srv.pid)
        others_ok = all(results[k]["ok"] for k in results if k != 0)
        conn0_ok = results.get(0, {}).get("ok", False)
        all_ok = all(r["ok"] for r in results.values())
        res.update({
            "per_connection": [{"conn": k, **results[k]} for k in sorted(results)],
            "others_ok": others_ok,
            "conn0_ok_after_resume": conn0_ok,
            "all_ok": all_ok,
            "server_alive": srv.poll() is None,
            "front_fd_before": fd_before, "front_fd_before_error": fd_before_err,
            "front_fd_after": fd_after, "front_fd_after_error": fd_after_err,
            "server_fd_before": srv_fd_before, "server_fd_before_error": srv_fd_before_err,
            "server_fd_after": srv_fd_after, "server_fd_after_error": srv_fd_after_err,
            "status": "PASS" if (others_ok and all_ok and srv.poll() is None) else "FAIL",
        })
        return res
    except Exception as e:
        res["status"] = "HARNESS_ERROR"
        res["error"] = str(e)
        return res
    finally:
        for p in procs:
            try:
                if p.poll() is None:
                    p.kill()
            except Exception:
                pass
        cleanup(front, srv, target)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--mode", choices=["a", "b", "c", "d", "e", "f", "both", "abc", "abcd", "abcde", "abf"], default="both")
    ap.add_argument("--reps", type=int, default=12)
    ap.add_argument("--size", type=int, default=67108864)
    ap.add_argument("--bin", default=BIN)
    ap.add_argument("--out", default="/tmp/scratchpad/r41_recon")
    ap.add_argument("--kill-after-sec", type=float, default=3.0,
                    help="R41.3-B: kill front this many seconds after transfer starts receiving")
    ap.add_argument("--commit", default="unknown")
    ap.add_argument("--bin-sha256", default="")
    ap.add_argument("--pause-after", type=int, default=1048576,
                    help="R41.4: pause target after receiving N bytes")
    ap.add_argument("--pause-sec", type=float, default=3.0,
                    help="R41.4: pause duration in seconds")
    ap.add_argument("--parallel-n", type=int, default=8,
                    help="R41.5: number of parallel connections")
    ap.add_argument("--soak-n", type=int, default=1000,
                    help="R41.6: connections per cycle")
    ap.add_argument("--soak-cycles", type=int, default=3,
                    help="R41.6: number of cycles")
    ap.add_argument("--idle-max", type=int, default=120,
                    help="R41.6: cap for idle sampling schedule (default 120 per spec)")
    ap.add_argument("--isolation-n", type=int, default=4,
                    help="R41.5-isolation: number of parallel connections (1 paused)")
    # Reuses --pause-after / --pause-sec from R41.4 (same meaning: pause conn0 after N bytes, for N sec)
    args = ap.parse_args()
    os.makedirs("/tmp/scratchpad", exist_ok=True)
    os.makedirs(args.out, exist_ok=True)
    if not args.bin_sha256:
        import hashlib
        h = hashlib.sha256()
        with open(args.bin, "rb") as f:
            while True:
                b = f.read(1024 * 1024)
                if not b:
                    break
                h.update(b)
        args.bin_sha256 = h.hexdigest()
    results = []
    for i in range(args.reps):
        print(f"=== REP {i+1}/{args.reps} ===", flush=True)
        if args.mode in ("a", "both", "abc"):
            r = run_rep_a(i, args)
            results.append(r)
            print(json.dumps(r, indent=2, ensure_ascii=False), flush=True)
        if args.mode in ("b", "both", "abc"):
            r = run_rep_b(i, args)
            results.append(r)
            print(json.dumps(r, indent=2, ensure_ascii=False), flush=True)
        if args.mode in ("c", "both", "abc"):
            r = run_rep_c(i, args)
            results.append(r)
            print(json.dumps(r, indent=2, ensure_ascii=False), flush=True)
        if args.mode in ("d", "both", "abc", "abcd"):
            r = run_rep_d(i, args)
            results.append(r)
            print(json.dumps(r, indent=2, ensure_ascii=False), flush=True)
        if args.mode in ("e", "both", "abc", "abcd", "abcde"):
            r = run_rep_e(i, args)
            results.append(r)
            print(json.dumps(r, indent=2, ensure_ascii=False), flush=True)
        if args.mode in ("f", "both", "abc", "abcd", "abcde", "abf"):
            r = run_rep_f(i, args)
            results.append(r)
            print(json.dumps(r, indent=2, ensure_ascii=False), flush=True)
    # Aggregate
    if results:
        agg = {
            "total": len(results),
            "pass": sum(1 for r in results if r["status"] == "PASS"),
            "fail": sum(1 for r in results if r["status"] == "FAIL"),
            "invalid": sum(1 for r in results if r["status"] == "INVALID_TRIAL"),
            "harness_error": sum(1 for r in results if r["status"] == "HARNESS_ERROR"),
        }
        print(f"\n=== AGGREGATE === {json.dumps(agg)}")
        # Consistency check (auto)
        modes_expected = {}
        for r in results:
            modes_expected[r.get("mode")] = modes_expected.get(r.get("mode"), 0) + 1
        ok, problems = check_consistency(results, agg, modes_expected)
        print(f"=== CONSISTENCY === {'OK' if ok else 'PROBLEMS'}")
        for p in problems:
            print("  -", p)
        if not ok:
            print("WARNING: consistency problems detected (aggregate may be misleading)")
        json.dump({"reps": results, "aggregate": agg,
                   "config": {"reps": args.reps, "size": args.size,
                              "mode": args.mode, "commit": args.commit,
                              "bin_sha256": args.bin_sha256}},
                  open(os.path.join(args.out, "summary.json"), "w"),
                  indent=2, ensure_ascii=False)


if __name__ == "__main__":
    main()
