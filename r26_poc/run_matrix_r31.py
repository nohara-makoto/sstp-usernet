#!/usr/bin/env python3
"""R31/R32 small-buffer and high-BDP matrix for the isolated credit PoC.

Representative combinations, not a full Cartesian product. Records exact bytes
and SHA-256, throughput, peak/steal RSS/PSS, queue occupancy, credits and
elapsed time from the PoC metrics. Memory governance is checked by running a
large transfer with a small window/queue and asserting the server peak RSS
stays bounded (not proportional to total bytes).

Usage: python3 r26_poc/run_matrix_r31.py [--quick] [--out DIR]
Experimental dev harness only (loopback, dummy data).
"""
import argparse
import json
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
RUN_CASE = os.path.join(HERE, "run_case.py")


def run_case(behavior, size, window, queue, chunk, max_frame=None, slow_read=0,
             slow_send=0, session_budget=2 * 1024 * 1024 * 1024,
             global_budget=4 * 1024 * 1024 * 1024, timeout=300, tag="r31"):
    cmd = [sys.executable, "-u", RUN_CASE, "--mode", "credit",
           "--window", str(window), "--queue", str(queue),
           "--behavior", behavior, "--size", str(size), "--chunk", str(chunk),
           "--slow-read-ms", str(slow_read), "--slow-send-ms", str(slow_send),
           "--session-budget", str(session_budget),
           "--global-budget", str(global_budget),
           "--timeout", str(timeout), "--tag", tag]
    if max_frame:
        cmd += ["--max-frame", str(max_frame)]
    t0 = time.time()
    try:
        p = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout + 60)
        rc, out, err = p.returncode, p.stdout, p.stderr
    except subprocess.TimeoutExpired as e:
        rc = None
        out = (e.stdout or b"").decode("utf-8", "replace") if isinstance(e.stdout, bytes) else (e.stdout or "")
        err = (e.stderr or b"").decode("utf-8", "replace") if isinstance(e.stderr, bytes) else (e.stderr or "")
    elapsed = time.time() - t0
    try:
        d = json.loads(out)
    except Exception:
        d = {"result": None, "server_log_tail": (out or "")[-2000:] + (err or "")[-2000:]}
    d["_harness_elapsed_s"] = round(elapsed, 3)
    d["_client_rc"] = rc
    return d


def metrics(d):
    sm = d.get("server_metrics") or {}
    cm = d.get("client_metrics") or {}
    r = d.get("result") or {}
    size = r.get("sent") or r.get("received") or 0
    elapsed = d.get("_harness_elapsed_s") or d.get("elapsed_s") or 0
    return {
        "ok": bool(r.get("ok")),
        "sent": r.get("sent"),
        "received": r.get("received"),
        "sent_sha256": r.get("sent_sha256"),
        "recv_sha256": r.get("recv_sha256") or r.get("expected_sha256"),
        "elapsed_s": d.get("_harness_elapsed_s"),
        "throughput_mib_s": round(size / (1024 * 1024) / elapsed, 3) if elapsed > 0 else None,
        "server_peak_rss_kb": sm.get("peak_rss_kb"),
        "server_peak_pss_kb": sm.get("peak_pss_kb"),
        "server_peak_recv_q_plus_hold": sm.get("peak_recv_q_plus_hold"),
        "server_peak_send_credit": sm.get("peak_send_credit"),
        "client_peak_rss_kb": cm.get("peak_rss_kb"),
        "client_peak_recv_q_plus_hold": cm.get("peak_recv_q_plus_hold"),
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--quick", action="store_true")
    ap.add_argument("--out", default=os.path.join(HERE, "evidence", "r29", "r31"))
    args = ap.parse_args()
    os.makedirs(args.out, exist_ok=True)

    K = 1024
    M = 1024 * K
    cases = []
    def add(behavior, size, window, queue, chunk):
        cases.append((behavior, size, window, queue, chunk))
    # Small windows x frame/chunk sizes, 1 MiB, queue 16 (retain 1 KiB).
    for window in (4 * K, 8 * K, 16 * K, 32 * K, 64 * K, 128 * K, 256 * K):
        add("upload", 1 * M, window, 16, 4 * K)
    # Frame/chunk sizes at a small and a large window.
    for chunk in (1 * K, 2 * K, 4 * K, 8 * K, 16 * K):
        add("upload", 1 * M, 64 * K, 16, chunk)
    # Queue limits at a small window.
    for queue in (8, 16, 32, 64):
        add("upload", 1 * M, 32 * K, queue, 4 * K)
    # High-BDP comparison windows, progressive sizes.
    for window in (512 * K, 1 * M, 2 * M, 4 * M):
        add("upload", 32 * M, window, 32, 16 * K)
    # Progressive transfer sizes at a small window.
    for size in (10 * M, 32 * M):
        add("upload", size, 32 * K, 16, 4 * K)
    # Memory governance: large transfer, tiny window/queue, raised budgets.
    add("upload", 128 * M, 8 * K, 8, 4 * K)
    add("upload", 256 * M, 8 * K, 8, 4 * K)
    # Bidirectional small-buffer sanity.
    add("fullduplex", 4 * M, 16 * K, 16, 4 * K)

    if args.quick:
        cases = [c for c in cases if c[1] <= 32 * M and c[4] in (4 * K, 16 * K)]

    results = []
    for behavior, size, window, queue, chunk in cases:
        tag = f"{behavior}-{size}-{window}-{queue}-{chunk}"
        d = run_case(behavior, size, window, queue, chunk, tag=tag)
        m = metrics(d)
        m.update({"behavior": behavior, "size": size, "window": window,
                  "queue": queue, "chunk": chunk, "tag": tag})
        results.append(m)
        print(f"{'PASS' if m['ok'] else 'FAIL'} {tag:24s} size={size} w={window} "
              f"q={queue} chunk={chunk} thr={m['throughput_mib_s']}MiB/s "
              f"srvRSS={m['server_peak_rss_kb']}KB q={m['server_peak_recv_q_plus_hold']}",
              flush=True)
        with open(os.path.join(args.out, f"{tag}.json"), "w") as f:
            json.dump(d, f, indent=1)

    # Memory governance assertions.
    mem = [r for r in results if r["size"] in (128 * M, 256 * M)]
    mem_ok = bool(mem) and all(r["ok"] and r["server_peak_rss_kb"]
                              and r["server_peak_rss_kb"] < 200 * 1024 for r in mem)
    passed = sum(1 for r in results if r["ok"])
    summary = {"total": len(results), "passed": passed, "failed": len(results) - passed,
               "memory_governance_ok": mem_ok, "cases": results}
    with open(os.path.join(args.out, "summary.json"), "w") as f:
        json.dump(summary, f, indent=1)
    print(f"\nR31 MATRIX SUMMARY: {passed}/{len(results)} ok, memory_governance_ok={mem_ok}")
    return 0 if passed == len(results) and mem_ok else 1


if __name__ == "__main__":
    raise SystemExit(main())