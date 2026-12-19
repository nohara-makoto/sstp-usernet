import argparse
import json
import os
import signal
import socket
import subprocess
import sys
import time

CWD = os.path.dirname(os.path.abspath(__file__))
PY = sys.executable


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--mode", default="credit")
    ap.add_argument("--window", type=int, default=65536)
    ap.add_argument("--queue", type=int, default=16)
    ap.add_argument("--max-frame", type=int, default=262144)
    ap.add_argument("--behavior", default="echo")
    ap.add_argument("--size", type=int, default=4096)
    ap.add_argument("--chunk", type=int, default=4096)
    ap.add_argument("--eof-after", action="store_true")
    ap.add_argument("--slow-read-ms", type=int, default=0)
    ap.add_argument("--slow-send-ms", type=int, default=0)
    ap.add_argument("--stall-ms", type=int, default=0)
    ap.add_argument("--server-behavior", default=None)
    ap.add_argument("--cancel-point", default="none")
    ap.add_argument("--cancel-timeout-ms", type=int, default=5000)
    ap.add_argument("--cancel-mode", default="reset")
    ap.add_argument("--deadline-sec", type=float, default=0.0)
    ap.add_argument("--session-budget", type=int, default=8 * 1024 * 1024)
    ap.add_argument("--global-budget", type=int, default=64 * 1024 * 1024)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--timeout", type=float, default=60.0)
    ap.add_argument("--tag", default="case")
    ap.add_argument("--cycles", type=int, default=0)
    ap.add_argument("--recover-mode", default="")
    args = ap.parse_args()

    port = free_port()
    tag = args.tag
    srv_metrics = f"/tmp/r26_{tag}_srv.json"
    cli_metrics = f"/tmp/r26_{tag}_cli.json"
    for p in (srv_metrics, cli_metrics):
        try:
            os.unlink(p)
        except FileNotFoundError:
            pass

    srv_log = open(f"/tmp/r26_{tag}_srv.log", "wb")
    srv = subprocess.Popen(
        [PY, "-m", "r26_poc.app", "server", "--bind", "127.0.0.1", "--port", str(port),
         "--mode", args.mode, "--window", str(args.window), "--queue", str(args.queue),
         "--max-frame", str(args.max_frame), "--behavior",
         args.server_behavior or args.behavior,
         "--size", str(args.size), "--chunk", str(args.chunk), "--seed", str(args.seed),
         "--slow-read-ms", str(args.slow_read_ms), "--slow-send-ms", str(args.slow_send_ms),
         "--stall-ms", str(args.stall_ms),
         "--session-budget", str(args.session_budget),
         "--global-budget", str(args.global_budget),
         "--metrics", srv_metrics],
        cwd=CWD, stdout=srv_log, stderr=subprocess.STDOUT,
    )
    time.sleep(0.5)
    cmd = [PY, "-m", "r26_poc.app", "client", "--bind", "127.0.0.1", "--port", str(port),
           "--mode", args.mode, "--window", str(args.window), "--queue", str(args.queue),
           "--max-frame", str(args.max_frame), "--behavior", args.behavior,
           "--size", str(args.size), "--chunk", str(args.chunk),
           "--slow-read-ms", str(args.slow_read_ms), "--slow-send-ms", str(args.slow_send_ms),
           "--stall-ms", str(args.stall_ms),
           "--session-budget", str(args.session_budget),
           "--global-budget", str(args.global_budget),
           "--cancel-point", args.cancel_point,
           "--cancel-mode", args.cancel_mode,
           "--cancel-timeout-ms", str(args.cancel_timeout_ms),
           "--deadline-sec", str(args.deadline_sec),
           "--metrics", cli_metrics]
    if args.eof_after:
        cmd.append("--eof-after")
    if args.cycles > 0:
        cmd += ["--cycles", str(args.cycles)]
    if args.recover_mode:
        cmd += ["--recover-mode", args.recover_mode]
    t0 = time.time()
    try:
        p = subprocess.run(cmd, cwd=CWD, capture_output=True, text=True, timeout=args.timeout)
        rc, out, err = p.returncode, p.stdout, p.stderr
    except subprocess.TimeoutExpired as e:
        rc = None
        out = e.stdout or ""
        err = e.stderr or ""
        if isinstance(out, bytes):
            out = out.decode("utf-8", "replace")
        if isinstance(err, bytes):
            err = err.decode("utf-8", "replace")
    elapsed = time.time() - t0
    srv.send_signal(signal.SIGTERM)
    try:
        srv.wait(timeout=3)
    except subprocess.TimeoutExpired:
        srv.kill()
        srv.wait()
    srv_log.close()

    result = None
    for line in (out or "").splitlines():
        line = line.strip()
        if line.startswith("{"):
            try:
                result = json.loads(line)
            except Exception:
                pass
    srv_metrics = json.load(open(srv_metrics)) if os.path.exists(srv_metrics) else None
    cli_metrics = json.load(open(cli_metrics)) if os.path.exists(cli_metrics) else None
    summary = {
        "tag": tag, "mode": args.mode, "behavior": args.behavior, "size": args.size,
        "window": args.window, "queue": args.queue, "eof_after": args.eof_after,
        "slow_read_ms": args.slow_read_ms, "client_rc": rc, "elapsed_s": round(elapsed, 3),
        "result": result, "server_metrics": srv_metrics, "client_metrics": cli_metrics,
        "server_log_tail": open(f"/tmp/r26_{tag}_srv.log").read()[-2000:],
        "server_log_full": open(f"/tmp/r26_{tag}_srv.log").read(),
        "client_log_tail": (err or "")[-2000:],
    }
    print(json.dumps(summary, indent=2))
    ok = bool(result and result.get("ok"))
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())