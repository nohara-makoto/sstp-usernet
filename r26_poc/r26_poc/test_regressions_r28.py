#!/usr/bin/env python3
"""R28 deterministic regression tests for the isolated credit PoC.

Each test maps to an R26/R27 failure:
  1. read() dropped DATA after the buffer refactor (echo truncated to 0).
  2. EOF returned while DATA remained in held/overflow (truncation).
  3. writer blocked on out_data starved CREDIT (upload hang).
  4. echo queue < window caused circular backpressure/truncation.
  5. non-compliant sender must fail closed with bounded memory (nofire_bounded).
  6. credit state machine invariants/duplicate grants/overflow.

Run: python3 -m r26_poc.test_regressions_r28
Experimental dev harness only (loopback, dummy data); not a product test.
Exits 0 only if every check passes.
"""
import json
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))  # outer r26_poc/
RUN_CASE = os.path.join(HERE, "run_case.py")


def run_case(mode, behavior, size, window, queue, chunk, slow=0, timeout=120, tag="reg",
             extra=None):
    cmd = [sys.executable, "-u", RUN_CASE, "--mode", mode,
           "--window", str(window), "--queue", str(queue),
           "--behavior", behavior, "--size", str(size), "--chunk", str(chunk),
           "--slow-read-ms", str(slow), "--timeout", str(timeout), "--tag", tag]
    if extra:
        cmd += extra
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout + 40)
    try:
        return json.loads(p.stdout)
    except Exception:
        return {"result": None, "server_log_tail": p.stdout[-2000:] + p.stderr[-2000:]}


def check(name, cond, detail=""):
    print(f"{'PASS' if cond else 'FAIL'}: {name} {detail}", flush=True)
    return cond


def main():
    ok = True

    # 6. Credit state machine self-test.
    sys.path.insert(0, HERE)
    from r26_poc import credit_state
    ok &= check("credit_state self-test", credit_state.self_test() is True)

    # 1/2/4. Echo at the previously failing 256K window/queue-32 config with
    # fast and slow consumers: exercises the missing read() return and EOF
    # draining of held/overflow, plus the echo queue >= window rule.
    for tag, slow in (("r28_reg_echo_256k_fast", 0),
                      ("r28_reg_echo_256k_slow", 5)):
        d = run_case("credit", "echo", 1024 * 1024, 262144, 32, 1024,
                     slow=slow, tag=tag)
        r = d.get("result") or {}
        ok &= check(f"echo 1MiB w256K q32 c1k slow={slow}",
                    r.get("ok") and r.get("sent") == r.get("received") == 1024 * 1024,
                    f"sent={r.get('sent')} recv={r.get('received')}")

    # 3. Upload with credits returning while the sender waits (previously
    # hung: writer starved of CREDIT / upload credit return).
    d = run_case("credit", "upload", 1024 * 1024, 16384, 16, 1024,
                 tag="r28_reg_upload_16k")
    r = d.get("result") or {}
    ok &= check("upload 1MiB w16K q16 credit return",
                r.get("ok") and r.get("sent") == 1024 * 1024,
                f"sent={r.get('sent')}")

    # Non-pausing bounded receiver with a compliant sender (R27 credit_bounded
    # BLOCKED previously; now passes).
    d = run_case("credit_bounded", "echo", 1024 * 1024, 16384, 16, 1024,
                 tag="r28_reg_credit_bounded")
    r = d.get("result") or {}
    ok &= check("credit_bounded echo 1MiB w16K q16",
                r.get("ok") and r.get("sent") == r.get("received") == 1024 * 1024,
                f"sent={r.get('sent')} recv={r.get('received')}")

    # 5. Non-compliant fire-and-forget sender + bounded non-pausing receiver:
    # must abort credit_violation at the window with bounded memory (no
    # unbounded allocation), independent of the 32 MiB total.
    d = run_case("nofire_bounded", "discard", 32 * 1024 * 1024, 65536, 16, 16384,
                 slow=5, timeout=60, tag="r28_reg_nofire_bounded_32m")
    srv = d.get("server_log_tail", "")
    sm = d.get("server_metrics") or {}
    bounded = (sm.get("peak_rss_kb") or 10**9) < 40 * 1024
    ok &= check("non-compliant fail-closed credit_violation + bounded RSS",
                "credit_violation" in srv and bounded,
                f"rss_kb={sm.get('peak_rss_kb')} queue={sm.get('peak_recv_q_plus_hold')}")

    # R29 P4: independent full-duplex, RESET/abrupt recovery, and persistent
    # multi-cycle cancellation/recovery (server abort evidence in full log).
    d = run_case("credit", "fullduplex", 1024 * 1024, 16384, 16, 1024, tag="r29_reg_full")
    r = d.get("result") or {}
    ok &= check("fullduplex 1MiB w16K q16 (independent directions)",
                r.get("ok") and r.get("sent") == r.get("received") == 1024 * 1024,
                f"sent={r.get('sent')} recv={r.get('received')}")

    for behavior, key, tag in (("reset_recover", "abort reason=reset", "r29_reg_reset"),
                              ("abrupt_recover", "abort reason=transport_eof", "r29_reg_abrupt")):
        d = run_case("credit", behavior, 1024 * 1024, 16384, 16, 1024, tag=tag)
        r = d.get("result") or {}
        full = d.get("server_log_full", d.get("server_log_tail", ""))
        ok &= check(f"{behavior} 1MiB (first abort + second full echo)",
                    r.get("ok") and r.get("sent") == r.get("received") == 1024 * 1024
                    and key in full,
                    f"sent={r.get('sent')} recv={r.get('received')} abort={key in full}")

    d = run_case("credit", "multi_recover", 1024 * 1024, 16384, 16, 1024, tag="r29_reg_multi",
                 extra=["--cycles", "3", "--recover-mode", "reset"])
    r = d.get("result") or {}
    full = d.get("server_log_full", d.get("server_log_tail", ""))
    n_abort = sum(1 for ln in full.splitlines() if "abort reason=reset" in ln)
    ok &= check("multi_recover 3 cycles (persistent cancellation/recovery)",
                r.get("ok") and r.get("sent") == r.get("received") == 1024 * 1024 and n_abort >= 3,
                f"sent={r.get('sent')} recv={r.get('received')} aborts={n_abort}")

    print(f"\nREGRESSION SUMMARY: {'PASS' if ok else 'FAIL'}")
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())