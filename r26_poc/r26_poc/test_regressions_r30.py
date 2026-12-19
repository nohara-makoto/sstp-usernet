#!/usr/bin/env python3
"""R30 deterministic lifecycle/full-duplex regressions for the credit PoC.

Covers the R30 checklist that R28/R29 did not: independent simultaneous
bidirectional exhaustion, asymmetric/slow both sides, cancellation while
blocked on credit/data/write, absolute deadline with partial progress, FIN
ordering/drain, control-frame starvation, repeated connections, ordinary
exhaustion waiting (not terminating), and resource/task recovery.

Run: python3 -m r26_poc.test_regressions_r30
Experimental dev harness only (loopback, dummy data); not a product test.
Exits 0 only if every check passes.
"""
import json
import os
import sys

HERE = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))  # outer r26_poc/
RUN_CASE = os.path.join(HERE, "run_case.py")


def run_case(behavior, size, window, queue, chunk, slow_read=0, slow_send=0,
             stall_ms=0, cancel_point="none", cancel_mode="reset",
             cancel_timeout_ms=5000, deadline_sec=0,
             cycles=0, server_behavior=None, timeout=120, tag="r30"):
    cmd = [sys.executable, "-u", RUN_CASE, "--mode", "credit",
           "--window", str(window), "--queue", str(queue),
           "--behavior", behavior,
           "--server-behavior", server_behavior or behavior,
           "--size", str(size), "--chunk", str(chunk),
           "--slow-read-ms", str(slow_read), "--slow-send-ms", str(slow_send),
           "--stall-ms", str(stall_ms),
           "--cancel-point", cancel_point,
           "--cancel-mode", cancel_mode,
           "--cancel-timeout-ms", str(cancel_timeout_ms),
           "--deadline-sec", str(deadline_sec),
           "--timeout", str(timeout), "--tag", tag]
    if cycles > 0:
        cmd += ["--cycles", str(cycles)]
    p = subprocess_run(cmd, timeout=timeout + 60)
    try:
        return json.loads(p["stdout"])
    except Exception:
        return {"result": None, "server_log_tail": p["stdout"][-2000:] + p["stderr"][-2000:]}


def subprocess_run(cmd, timeout):
    import subprocess
    try:
        p = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
        return {"stdout": p.stdout, "stderr": p.stderr, "rc": p.returncode}
    except subprocess.TimeoutExpired as e:
        out = e.stdout or ""
        err = e.stderr or ""
        if isinstance(out, bytes):
            out = out.decode("utf-8", "replace")
        if isinstance(err, bytes):
            err = err.decode("utf-8", "replace")
        return {"stdout": out, "stderr": err, "rc": None}


def check(name, cond, detail=""):
    print(f"{'PASS' if cond else 'FAIL'}: {name} {detail}", flush=True)
    return bool(cond)


def no_violation(summary):
    log = summary.get("server_log_full") or summary.get("server_log_tail") or ""
    return "credit_violation" not in log


def main():
    ok = True
    sys.path.insert(0, HERE)
    from r26_poc import credit_state
    ok &= check("credit_state self-test", credit_state.self_test() is True)

    # Independent simultaneous bidirectional exhaustion with slow readers on
    # both sides (client slow-read now applies to the fullduplex receiver).
    d = run_case("fullduplex", 1024 * 1024, 4096, 16, 1024, slow_read=2,
                 timeout=90, tag="r30_full_both_slow")
    r = d.get("result") or {}
    ok &= check("fullduplex both-slow 1MiB w4K q16 (simultaneous exhaustion)",
                r.get("ok") and r.get("sent") == r.get("received") == 1024 * 1024
                and r.get("sent_sha256") == r.get("recv_sha256")
                and no_violation(d),
                f"sent={r.get('sent')} recv={r.get('received')} "
                f"violation={not no_violation(d)}")

    # Asymmetric: server download is slow-sent, client receive is fast.
    d = run_case("download", 8 * 1024 * 1024, 16384, 16, 4096, slow_send=2,
                 timeout=120, tag="r30_download_asym")
    r = d.get("result") or {}
    ok &= check("download asym 8MiB w16K q16 (slow server send/fast client)",
                r.get("ok") and r.get("received") == 8 * 1024 * 1024
                and r.get("recv_sha256") == r.get("expected_sha256"),
                f"recv={r.get('received')}")

    # Cancellation while blocked on credit, then recovery echo.
    d = run_case("cancel_recover", 8 * 1024 * 1024, 8192, 16, 4096,
                 slow_read=2, cancel_point="credit", cancel_timeout_ms=5000,
                 timeout=120, tag="r30_cancel_credit")
    r = d.get("result") or {}
    f = r.get("first") or {}
    s = r.get("second") or {}
    ok &= check("cancel_credit_wait + recovery",
                r.get("ok") and f.get("observed") and f.get("blocked_credit", 0) > 0
                and bool(f.get("abort")) and s.get("ok"),
                f"observed={f.get('observed')} cb={f.get('blocked_credit')} "
                f"abort={f.get('abort')} second_ok={s.get('ok')}")

    # Cancellation while blocked waiting for DATA (server download slow-send),
    # then recovery.
    d = run_case("cancel_recover", 8 * 1024 * 1024, 16384, 16, 4096,
                 slow_send=2, cancel_point="data", cancel_timeout_ms=5000,
                 server_behavior="download_then_eof", timeout=120,
                 tag="r30_cancel_data")
    r = d.get("result") or {}
    f = r.get("first") or {}
    s = r.get("second") or {}
    ok &= check("cancel_data_wait + recovery",
                r.get("ok") and f.get("observed") and f.get("blocked_read", 0) > 0
                and bool(f.get("abort")) and s.get("ok"),
                f"observed={f.get('observed')} cr={f.get('blocked_read')} "
                f"abort={f.get('abort')} second_ok={s.get('ok')}")

    # Cancellation while the client writer is blocked on the downstream link
    # (large window so credit is not the blocker; slow server reader causes
    # transport backpressure), then recovery.
    d = run_case("cancel_recover", 32 * 1024 * 1024, 8388608, 16, 65536,
                 stall_ms=3000, cancel_point="write", cancel_timeout_ms=8000,
                 server_behavior="stall_then_echo", timeout=180,
                 tag="r30_cancel_write")
    r = d.get("result") or {}
    f = r.get("first") or {}
    s = r.get("second") or {}
    ok &= check("cancel_write_wait + recovery",
                r.get("ok") and f.get("observed") and f.get("blocked_write", 0) > 0
                and bool(f.get("abort")) and s.get("ok"),
                f"observed={f.get('observed')} cw={f.get('blocked_write')} "
                f"abort={f.get('abort')} second_ok={s.get('ok')}")

    # Absolute deadline with partial progress: must not be extended by progress.
    d = run_case("deadline", 32 * 1024 * 1024, 8192, 16, 4096, slow_read=20,
                 deadline_sec=3, timeout=30, tag="r30_deadline")
    r = d.get("result") or {}
    ok &= check("absolute deadline with partial progress",
                bool(r.get("deadline_exceeded"))
                and 0 < (r.get("partial_sent") or 0) < 32 * 1024 * 1024
                and (r.get("elapsed_s") or 0) < 20,
                f"deadline={r.get('deadline_exceeded')} "
                f"partial_sent={r.get('partial_sent')} elapsed={r.get('elapsed_s')}")

    # FIN ordering: send all, half-close, server drains before responding;
    # tiny window/slow read stresses drain-before-EOF.
    d = run_case("eof_upstream", 1024 * 1024, 4096, 16, 1024, slow_read=2,
                 timeout=90, tag="r30_fin_drain")
    r = d.get("result") or {}
    resp = r.get("response") or ""
    total = None
    if resp.startswith("EOF:"):
        try:
            total = int(resp[4:].split()[0])
        except Exception:
            total = None
    ok &= check("FIN drain before EOF 1MiB w4K q16",
                r.get("ok") and resp.startswith("EOF:") and total == 1024 * 1024,
                f"resp={resp[:40]!r} total={total}")

    # Control/NDONE tail must not be starved by a DATA flood at a tiny window.
    d = run_case("fullduplex", 2 * 1024 * 1024, 4096, 16, 4096, slow_read=2,
                 timeout=120, tag="r30_control_starve")
    r = d.get("result") or {}
    ok &= check("control/NDONE not starved 2MiB w4K q16",
                r.get("ok") and no_violation(d),
                f"ok={r.get('ok')} violation={not no_violation(d)}")

    # Repeated connections on one server process: all pass, resources bounded.
    d = run_case("repeat_conn", 1024 * 1024, 16384, 16, 4096, cycles=8,
                 timeout=180, tag="r30_repeat")
    r = d.get("result") or {}
    conns = r.get("connections") or []
    sm = d.get("server_metrics") or {}
    all_conn_ok = bool(conns) and all(c.get("ok") for c in conns)
    rss = sm.get("peak_rss_kb") or 0
    q = sm.get("peak_recv_q_plus_hold") or 0
    ok &= check("repeat_connections 8x (all ok, bounded RSS/queue)",
                r.get("ok") and all_conn_ok and rss < 60 * 1024 and q < 1024 * 1024,
                f"conns_ok={all_conn_ok} n={len(conns)} rss_kb={rss} q={q}")

    # Ordinary credit exhaustion must wait, not terminate: slow credit release
    # with a tiny window completes and never aborts with credit_violation.
    d = run_case("upload", 8 * 1024 * 1024, 4096, 16, 1024, slow_read=1,
                 timeout=120, tag="r30_exhaust_wait")
    r = d.get("result") or {}
    ok &= check("ordinary exhaustion waits (8MiB w4K, slow credits)",
                r.get("ok") and r.get("sent") == 8 * 1024 * 1024 and no_violation(d),
                f"ok={r.get('ok')} sent={r.get('sent')} "
                f"violation={not no_violation(d)}")

    # Abrupt (RST) cancellation while blocked on credit, then recovery.
    d = run_case("cancel_recover", 8 * 1024 * 1024, 8192, 16, 4096,
                 slow_read=2, cancel_point="credit", cancel_mode="abrupt",
                 cancel_timeout_ms=5000, timeout=120, tag="r30_cancel_credit_abrupt")
    r = d.get("result") or {}
    f = r.get("first") or {}
    s = r.get("second") or {}
    ok &= check("cancel_credit_wait(abrupt/RST) + recovery",
                r.get("ok") and f.get("observed") and f.get("blocked_credit", 0) > 0
                and s.get("ok"),
                f"observed={f.get('observed')} cb={f.get('blocked_credit')} "
                f"abort={f.get('abort')} second_ok={s.get('ok')}")

    # Event-driven wakeups: the credit/read/write data-path functions must use
    # events/condition variables, not polling sleeps. (The metrics sampler in
    # connection.py sleeps by design; it is not on the data path.)
    src = open(os.path.join(HERE, "r26_poc", "connection.py")).read()

    def func(name):
        i = src.index(f"async def {name}")
        j = src.find("\n    async def ", i + 1)
        if j == -1:
            j = len(src)
        return src[i:j]

    data_paths = [
        func("_wait_credit"),
        func("read"),
        func("_writer_loop"),
    ]
    ok &= check("event-driven credit path (no polling sleep in data-path functions)",
                all("asyncio.sleep" not in seg for seg in data_paths)
                and "_in_event.wait" in src and "credit_cv.wait" in src
                and "_out_event.wait" in src,
                "data-path functions use events/conditions; no sleep")

    print(f"\nR30 REGRESSION SUMMARY: {'PASS' if ok else 'FAIL'}")
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())