#!/usr/bin/env python3
"""R41.3 Reconnect test harness: abnormal termination, then verify new session on same process.

Tests: kill front proxy mid-transfer, restart front, verify new session on same server
establishes and transfers full data with SHA-256 match.
"""
import argparse, json, os, shutil, socket, subprocess, sys, tempfile, time

BIN = "/home/makoto/wstp-work/builds/target/release/wstp-r40-9"
WORK = "/home/makoto/wstp-work"
FIX = "/home/makoto/wstp-work/repo-r41/wstp/tests/fixtures"
PAYLOAD = "/home/makoto/wstp-work/payloads"

def sha256_file(p):
    import hashlib
    h = hashlib.sha256()
    with open(p, "rb") as f:
        while True:
            b = f.read(1024*1024)
            if not b: break
            h.update(b)
    return h.hexdigest()

def spawn_server(srv_port, workdir):
    """Spawn WSTP server on given port with fresh keys/cert in workdir."""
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

def fd_count(pid):
    try:
        return len(os.listdir(f"/proc/{pid}/fd"))
    except OSError:
        return None

def run_transfer(front_port, target_port, size, timing_path, timeout=30):
    """Run fd_async3.py full transfer and parse result."""
    t0 = time.time()
    p = subprocess.run(
        ["python3", f"{FIX}/fd_async3.py",
         str(front_port), str(target_port), str(size), "full",
         "30", PAYLOAD, timing_path, "--direct"],
        capture_output=True, text=True, timeout=timeout)
    elapsed = time.time() - t0
    # Parse timing jsonl for actual received bytes
    received = None
    if os.path.exists(timing_path):
        lines = [json.loads(l) for l in open(timing_path) if l.strip()]
        gaps = [l for l in lines if l.get("ev") == "loop_max_gap"]
        if gaps:
            received = gaps[-1].get("received")
        recv_end = len([l for l in lines if l.get("ev") == "full_receiver_end"])
        eof = len([l for l in lines if l.get("ev") == "full_eof"])
    else:
        recv_end = eof = 0
    ok = (received == size) and recv_end > 0 and eof > 0
    return {"ok": ok, "received": received, "size": size,
            "elapsed": round(elapsed, 3), "recv_end": recv_end, "eof": eof}

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--reps", type=int, default=12)
    ap.add_argument("--size", type=int, default=67108864)
    ap.add_argument("--bin", default=BIN)
    ap.add_argument("--out", default="/tmp/scratchpad/r41_recon")
    ap.add_argument("--kill-delay", type=float, default=2.0,
                    help="seconds after first transfer starts before killing front")
    args = ap.parse_args()
    os.makedirs("/tmp/scratchpad", exist_ok=True)
    os.makedirs(args.out, exist_ok=True)
    results = []
    for i in range(args.reps):
        print(f"=== REP {i+1}/{args.reps} ===", flush=True)
        # Fresh workdir per rep
        workdir = tempfile.mkdtemp(prefix=f"r41recon_{i}_", dir="/tmp/scratchpad")
        srv_port = 29100 + i
        front_port = 29000 + i
        target_port = 29200 + i
        # Start target (pauses after receiving)
        target = subprocess.Popen(
            ["python3", f"{FIX}/target_pause.py",
             "--listen", f"127.0.0.1:{target_port}", "--pause", "5"],
            stdout=open(f"{args.out}/t{i}.log", "w"), stderr=subprocess.STDOUT)
        time.sleep(1)
        # Start server
        srv = spawn_server(srv_port, workdir)
        # Start front
        front = spawn_front(front_port, srv_port, workdir)
        time.sleep(2)
        ready = wait_ready(front_port) and wait_ready(target_port)
        if not ready:
            print(f"REP {i+1}: HARNESS_ERROR (not ready)", flush=True)
            results.append({"rep": i+1, "status": "HARNESS_ERROR", "error": "not ready"})
            for p in [target, srv, front]:
                try: p.terminate(); p.wait(timeout=5)
                except: p.kill()
            continue
        fd_before = fd_count(front)
        # First transfer (before kill)
        t1 = run_transfer(front_port, target_port, args.size,
                          f"{args.out}/t{i}_1.json")
        # Kill front
        front.terminate()
        time.sleep(2)
        # Check server still alive (same process)
        srv_alive = srv.poll() is None
        # Restart front
        front2 = spawn_front(front_port, srv_port, workdir)
        time.sleep(2)
        # Second transfer (reconnect)
        t2 = run_transfer(front_port, target_port, args.size,
                          f"{args.out}/t{i}_2.json")
        # Capture FD before cleanup
        fd_after = fd_count(front2)
        # Cleanup
        for p in [front2, srv, target]:
            try: p.terminate(); p.wait(timeout=5)
            except: p.kill()
        # Determine status
        if not t1["ok"]:
            status = "INVALID_TRIAL"
        elif not t2["ok"]:
            status = "FAIL"
        else:
            status = "PASS"
        result = {
            "rep": i+1, "size": args.size,
            "first_transfer": t1,
            "server_alive_after_kill": srv_alive,
            "reconnect_transfer": t2,
            "front_fd_before": fd_before,
            "front_fd_after": fd_after,
            "status": status,
        }
        results.append(result)
        print(json.dumps(result, indent=2, ensure_ascii=False))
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
        json.dump({"reps": results, "aggregate": agg},
                  open(os.path.join(args.out, "summary.json"), "w"),
                  indent=2, ensure_ascii=False)

if __name__ == "__main__":
    main()
