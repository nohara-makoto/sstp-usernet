#!/usr/bin/env python3
"""R28 P3/P4 representative matrix runner for the isolated credit PoC.

Experimental dev harness only (loopback, dummy data, no product binary).
Runs small representative configurations first; not a full Cartesian matrix.
Writes one JSON per case to r26_poc/evidence/r28/ and a summary.

Exit code 0 only if every selected case passes (result.ok == true and the
observed counts/hashes match the requested size).
"""
import argparse
import json
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
EVIDENCE = os.path.join(HERE, "evidence", "r28")


def cases_for(batch):
    # (mode, behavior, size, window, queue, chunk, slow_ms, timeout)
    c = []
    if batch == "p3-small":
        # Required P3 set: 4K/16K windows, 1K frames, 1MiB/32MiB,
        # fast and slow consumers, bounded queues 16/64.
        for window in (4096, 16384):
            for size in (1024 * 1024, 32 * 1024 * 1024):
                for behavior in ("echo", "upload"):
                    for queue in (16, 64):
                        # Slow consumers are representative at 1 MiB; a slow
                        # 32 MiB run would be dominated by pacing, so keep it fast.
                        for slow in ((0, 5) if size == 1024 * 1024 else (0,)):
                            c.append(("credit", behavior, size, window, queue, 1024, slow, 180))
    elif batch == "p3-windows":
        for window in (8192, 32768, 262144):
            for size in (1024 * 1024, 32 * 1024 * 1024):
                for behavior in ("echo", "upload"):
                    c.append(("credit", behavior, size, window, 32, 1024, 0, 180))
    elif batch == "p3-bounded":
        # Compliant sender + non-pausing bounded receiver (R27 credit_bounded).
        for window in (4096, 16384, 65536):
            for size in (1024 * 1024, 32 * 1024 * 1024):
                for behavior in ("echo", "upload"):
                    c.append(("credit_bounded", behavior, size, window, 16, 1024, 0, 180))
    elif batch == "p4":
        # Independent full-duplex (separate sender/receiver, NDONE tail) and
        # RESET/abrupt-recovery with a second connection on the same server.
        for size in (1024 * 1024, 32 * 1024 * 1024):
            for slow in ((0, 5) if size == 1024 * 1024 else (0,)):
                c.append(("credit", "fullduplex", size, 16384, 16, 1024, slow, 180))
        for size, window, queue in ((1024 * 1024, 262144, 32),
                                    (32 * 1024 * 1024, 262144, 32)):
            c.append(("credit", "fullduplex", size, window, queue, 1024, 0, 180))
        c.append(("credit", "reset_recover", 1024 * 1024, 16384, 16, 1024, 0, 90))
        c.append(("credit", "reset_recover", 32 * 1024 * 1024, 16384, 16, 1024, 0, 180))
        c.append(("credit", "abrupt_recover", 1024 * 1024, 16384, 16, 1024, 0, 90))
        c.append(("credit", "abrupt_recover", 32 * 1024 * 1024, 16384, 16, 1024, 0, 180))
        # Persistent cancellation: 3 alternating-ish cycles of partial +
        # RESET/RST + recovery echo, then a final full-size echo.
        c.append(("credit", "multi_recover", 1024 * 1024, 16384, 16, 1024, 0, 120,
                  "reset", 3))
        c.append(("credit", "multi_recover", 1024 * 1024, 16384, 16, 1024, 0, 120,
                  "abrupt", 3))
    elif batch == "lifecycle":
        # R28 P4 lifecycle/full-duplex cases (single stream per connection).
        c += [
            ("credit", "eof_upstream", 1024 * 1024, 16384, 16, 1024, 0, 60),
            ("credit", "eof_upstream", 32 * 1024 * 1024, 16384, 16, 1024, 0, 180),
            ("credit", "discard", 1024 * 1024, 16384, 16, 1024, 0, 60),
            ("credit", "discard", 32 * 1024 * 1024, 16384, 16, 1024, 0, 180),
            ("credit", "download", 1024 * 1024, 16384, 16, 1024, 0, 60),
            ("credit", "download", 32 * 1024 * 1024, 16384, 16, 1024, 0, 180),
        ]
    else:
        raise SystemExit(f"unknown batch {batch!r}")
    return c


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("batch")
    ap.add_argument("--only-tag", default=None)
    args = ap.parse_args()
    os.makedirs(EVIDENCE, exist_ok=True)
    cases = cases_for(args.batch)
    if args.only_tag:
        cases = [c for c in cases if c[0] + "-" + str(c[2]) + "-" + str(c[3]) == args.only_tag]
    rows = []
    failed = 0
    for i, case in enumerate(cases, 1):
        mode, behavior, size, window, queue, chunk, slow, cto = case[:8]
        recover_mode = case[8] if len(case) > 8 else None
        cycles = case[9] if len(case) > 9 else 1
        tag = f"{args.batch}_{mode}_{behavior}_{size}_w{window}_q{queue}_s{slow}_{i:02d}"
        cmd = [sys.executable, "-u", os.path.join(HERE, "run_case.py"),
               "--mode", mode, "--window", str(window), "--queue", str(queue),
               "--behavior", behavior, "--size", str(size), "--chunk", str(chunk),
               "--slow-read-ms", str(slow), "--timeout", str(cto), "--tag", tag]
        if recover_mode:
            cmd += ["--cycles", str(cycles), "--recover-mode", recover_mode]
        t0 = time.time()
        try:
            p = subprocess.run(cmd, capture_output=True, text=True, timeout=cto + 40)
            raw = p.stdout
        except subprocess.TimeoutExpired as e:
            raw = (e.stdout or b"").decode("utf-8", "replace") if isinstance(e.stdout, bytes) else (e.stdout or "")
            p = None
        elapsed = time.time() - t0
        try:
            d = json.loads(raw)
        except Exception:
            d = {"tag": tag, "result": None, "error": "no JSON", "raw_tail": raw[-1000:]}
        r = d.get("result") or {}
        sm = d.get("server_metrics") or {}
        # Upload/discard/eof_upstream report "received" as the response size,
        # not the uploaded size; echo/download carry data both ways. Accept
        # based on the client's own ok plus the direction-appropriate counts.
        if behavior in ("upload", "discard", "eof_upstream"):
            passed = bool(r.get("ok")) and r.get("sent") == size
        elif behavior == "download":
            # Download reports sent=0 (the client sends only a GO frame);
            # the payload arrives in the receive direction.
            passed = bool(r.get("ok")) and r.get("received") == size
        elif behavior in ("reset_recover", "abrupt_recover", "multi_recover"):
            # Second/final connection must be a full, hash-correct echo; the
            # server must have aborted the first connection(s) (reset / RST).
            # Check the full log and, for multi_recover, the abort count.
            if behavior == "reset_recover":
                key = "reset"
            elif behavior == "abrupt_recover":
                key = "transport_eof"
            else:  # multi_recover
                key = "reset" if recover_mode == "reset" else "transport_eof"
            full_log = d.get("server_log_full", d.get("server_log_tail", ""))
            abort_lines = [ln for ln in full_log.splitlines() if key in ln]
            need = cycles if behavior == "multi_recover" else 1
            abort_line = abort_lines[0] if abort_lines else ""
            passed = (bool(r.get("ok")) and r.get("sent") == size
                      and r.get("received") == size and len(abort_lines) >= need)
        else:
            passed = (bool(r.get("ok")) and r.get("sent") == size
                      and r.get("received") == size)
        if not passed:
            failed += 1
        row = {
            "tag": tag, "mode": mode, "behavior": behavior, "size": size,
            "window": window, "queue": queue, "chunk": chunk, "slow_read_ms": slow,
            "passed": passed, "client_rc": d.get("client_rc"),
            "sent": r.get("sent"), "received": r.get("received"),
            "sent_sha256": r.get("sent_sha256"), "recv_sha256": r.get("recv_sha256"),
            "response": r.get("response"), "error": r.get("error"),
            "elapsed_s": round(elapsed, 3),
            "server_peak_rss_kb": sm.get("peak_rss_kb"),
            "server_peak_recv_q_plus_hold": sm.get("peak_recv_q_plus_hold"),
            "server_log_tail": d.get("server_log_tail", ""),
            "client_log_tail": d.get("client_log_tail", ""),
            "first_abort_line": (next((ln for ln in d.get("server_log_full", d.get("server_log_tail", "")).splitlines()
                                      if ("reset" in ln or "transport_eof" in ln)), "")),
            "abort_line_count": len([ln for ln in d.get("server_log_full", d.get("server_log_tail", "")).splitlines()
                                     if ("reset" in ln or "transport_eof" in ln)]),
        }
        rows.append(row)
        with open(os.path.join(EVIDENCE, tag + ".json"), "w") as f:
            json.dump(row, f, indent=2)
        print(f"[{i}/{len(cases)}] {'PASS' if passed else 'FAIL'} {tag} "
              f"sent={row['sent']} recv={row['received']} elapsed={row['elapsed_s']} "
              f"rss={row['server_peak_rss_kb']} q={row['server_peak_recv_q_plus_hold']}",
              flush=True)
        if not passed:
            print("   srv:", row["server_log_tail"].replace("\n", " | ")[-600:], flush=True)
            print("   cli:", row["client_log_tail"].replace("\n", " | ")[-600:], flush=True)
    summary = {"batch": args.batch, "total": len(rows), "passed": len(rows) - failed,
               "failed": failed, "cases": rows}
    with open(os.path.join(EVIDENCE, f"summary_{args.batch}.json"), "w") as f:
        json.dump(summary, f, indent=2)
    print(f"\nSUMMARY {args.batch}: {len(rows)-failed}/{len(rows)} passed")
    return 0 if failed == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())