#!/usr/bin/env python3
"""Regression tests for classify_transfer.py mode dispatch and the five
independent judgments.  Synthetic inputs only; no network required.

Covers upload, download, full, full-ab, bidir, bidir-direct and the keepopen
variants, each with a normal and an abnormal case.  The key regression is the
old download branch being overwritten by the final full/ASYNC_FULL path.
"""
import json
import os
import subprocess
import sys
import tempfile

CLS = os.path.join(os.path.dirname(os.path.abspath(__file__)), "classify_transfer.py")
SIZE = 1024
A = "a" * 64
B = "b" * 64
FAILS = []


def run(mode, client, sink, metrics=None, rc=0, srv="", front=""):
    d = tempfile.mkdtemp()
    cp = os.path.join(d, "client.out")
    sp = os.path.join(d, "sink.log")
    sr = os.path.join(d, "srv.log")
    fp = os.path.join(d, "front.log")
    mp = os.path.join(d, "metrics.jsonl")
    open(cp, "w").write(client)
    open(sp, "w").write(sink)
    open(sr, "w").write(srv)
    open(fp, "w").write(front)
    open(mp, "w").write(metrics if metrics is not None else
                      json.dumps({"hb_ok": 1, "hb_err": 0, "pong_cycles": 1}) + "\n")
    p = subprocess.run(
        [sys.executable, CLS, mode, cp, sp, sr, fp, mp, str(SIZE), str(rc)],
        capture_output=True, text=True)
    cls = ""
    for line in p.stdout.splitlines():
        if line.startswith("TRANSFER_CLASSIFICATION="):
            cls = line.split("=", 1)[1]
    return p.returncode, cls, p.stdout


def check(name, mode, client, sink, expected, rc=0, metrics=None, srv="", front=""):
    rc_out, cls, out = run(mode, client, sink, metrics, rc, srv, front)
    ok = cls == expected and (rc_out == 0) == (expected == "PASS")
    print(("PASS" if ok else "FAIL"), name, "->", cls, "rc", rc_out)
    if not ok:
        print(out)
        FAILS.append(name)


def hb():
    # pong_cycles>=2: the fork counts the first Pong too, so 2 = first+periodic.
    return json.dumps({"hb_ok": 1, "hb_err": 0, "pong_cycles": 2}) + "\n"


# download: the old classifier overwrote the download result with ASYNC_FULL.
check("download_normal", "download",
      f"ASYNC_DOWNLOAD size={SIZE} ok=True got={SIZE} eof=True ok\n"
      f"DOWNLOAD_EOF received=True error=None elapsed=1.00\n", "/dev/null",
      "PASS", metrics=hb())
check("download_data_fail", "download",
      f"ASYNC_DOWNLOAD size={SIZE} ok=False got={SIZE // 2} eof=False mismatch\n"
      f"DOWNLOAD_EOF received=False error=timeout elapsed=1.00\n", "/dev/null",
      "FAIL", metrics=hb())
check("download_eof_fail", "download",
      f"ASYNC_DOWNLOAD size={SIZE} ok=True got={SIZE} eof=True ok\n"
      f"DOWNLOAD_EOF received=False error=timeout elapsed=1.00\n", "/dev/null",
      "FAIL", metrics=hb())
check("download_unknown_mode_invalid", "bogus",
      "ASYNC_DOWNLOAD ok=True\n", "/dev/null", "INVALID", rc=0)

# heartbeat: a single first-Ping record is not PASS; final counters, all-period
# hb_err, and periodic pong_cycles are checked; unobserved -> UNKNOWN/INFERRED.
full_ok = (f"ASYNC_FULL size={SIZE} ok=True got={SIZE} eof=True ok\n"
           f"FULL_WRITE_EOF ok=True\n"
           f"FULL_EOF received=True error=None elapsed=1.00\n")
check("heartbeat_single_first_only_unknown", "full", full_ok, "/dev/null",
      "CONDITIONAL",
      metrics=json.dumps({"hb_ok": 1, "hb_err": 0, "pong_cycles": 0}) + "\n")
check("heartbeat_periodic_ok", "full", full_ok, "/dev/null", "CONDITIONAL",
      metrics=json.dumps({"hb_ok": 2, "hb_err": 0, "pong_cycles": 1}) + "\n")
check("heartbeat_first_only_pong1_unknown", "full", full_ok, "/dev/null",
      "CONDITIONAL",
      metrics=json.dumps({"hb_ok": 2, "hb_err": 0, "pong_cycles": 1}) + "\n")
check("heartbeat_periodic_two_cycles", "full", full_ok, "/dev/null", "PASS",
      metrics=json.dumps({"hb_ok": 2, "hb_err": 0, "pong_cycles": 2}) + "\n")
check("heartbeat_hb_err", "full", full_ok, "/dev/null", "FAIL",
      metrics=json.dumps({"hb_ok": 2, "hb_err": 1, "pong_cycles": 1}) + "\n")
check("heartbeat_no_metrics_inferred", "full", full_ok, "/dev/null",
      "CONDITIONAL", metrics="")

# abnormal scoping: the harness pre-connect probe must not fail a normal run,
# a target-conn marker and an unscoped marker must be kept and reported.
full_client = full_ok + "\nconn 0\n"
check("abnormal_preconnect_only_ok", "full", full_client, "/dev/null", "PASS",
      srv="PRE-TEST connection reset from readiness probe\n",
      front="", metrics=hb())
check("abnormal_target_conn_fail", "full", full_client, "/dev/null", "FAIL",
      srv="conn 0 connection reset in data connection\n",
      front="", metrics=hb())
check("abnormal_unscoped_kept_fail", "full", full_client, "/dev/null", "FAIL",
      srv="connection reset in unrelated log line (no id)\n",
      front="", metrics=hb())

# upload: sink JSONL total/eof is authoritative.
upload_sink = json.dumps({"ev": "total", "got": SIZE, "match": True}) + "\n"
upload_sink += json.dumps({"ev": "eof", "got": SIZE}) + "\n"
check("upload_normal", "upload",
      f"UPLOAD_WRITE_EOF ok=True err=None elapsed=0.00\n"
      f"UPLOAD_EOF received=True error=None elapsed=1.00\n"
      f"UPLOAD_SENT bytes={SIZE} sha256={A} expected={A}\n", upload_sink,
      "PASS", metrics=hb())
check("upload_incomplete", "upload",
      f"UPLOAD_WRITE_EOF ok=True err=None elapsed=0.00\n"
      f"UPLOAD_EOF received=True error=None elapsed=1.00\n"
      f"UPLOAD_SENT bytes={SIZE // 2} sha256={A} expected={A}\n",
      json.dumps({"ev": "total", "got": SIZE // 2, "match": False}) + "\n",
      "FAIL", metrics=hb())
check("upload_eof_fail", "upload",
      f"UPLOAD_WRITE_EOF ok=True err=None elapsed=0.00\n"
      f"UPLOAD_EOF received=False error=timeout elapsed=1.00\n"
      f"UPLOAD_SENT bytes={SIZE} sha256={A} expected={A}\n", upload_sink,
      "FAIL", metrics=hb())

# full
full_ok = (f"ASYNC_FULL size={SIZE} ok=True got={SIZE} eof=True ok\n"
           f"FULL_WRITE_EOF ok=True\n"
           f"FULL_EOF received=True error=None elapsed=1.00\n")
check("full_normal", "full", full_ok, "/dev/null", "PASS", metrics=hb())
check("full_incomplete", "full",
      f"ASYNC_FULL size={SIZE} ok=False got={SIZE // 2} eof=False mismatch\n"
      f"FULL_EOF received=False error=timeout elapsed=1.00\n", "/dev/null",
      "FAIL", metrics=hb())

# full-ab
fa_ok = (f"ASYNC_FULL_AB size={SIZE} ok=True got={SIZE} got_a={SIZE} eof=True ok\n"
         f"FULL_AB_WRITE_EOF ok=True\n"
         f"FULL_AB_EOF received=True error=None elapsed=1.00\n")
check("full_ab_normal", "full-ab", fa_ok, "/dev/null", "PASS", metrics=hb())
check("full_ab_one_side_short", "full-ab",
      f"ASYNC_FULL_AB size={SIZE} ok=False got={SIZE} got_a={SIZE // 2} eof=False\n"
      f"FULL_AB_EOF received=False error=timeout elapsed=1.00\n", "/dev/null",
      "FAIL", metrics=hb())

# bidir / bidir-direct / keepopen: target JSONL manifest + conn + ends.
def target_jsonl(ok=True, fatal=False, sha_a=A, sha_b=B, recv_size=SIZE, send_size=SIZE, recv_sha=None):
    rows = [
        {"ev": "manifest_expected", "file_a_sha": sha_a, "file_b_sha": sha_b},
        {"ev": "conn_end", "conn": 0, "recv_bytes": recv_size, "sent_bytes": send_size},
        {"ev": "recv_end", "conn": 0, "bytes": recv_size, "sha256": recv_sha or sha_a,
         "first_mismatch": None},
        {"ev": "send_end", "conn": 0, "bytes": send_size, "sha256": sha_b, "match": True},
    ]
    if fatal:
        rows.append({"ev": "conn_fatal", "conn": 0, "err": "boom"})
    return "".join(json.dumps(r) + "\n" for r in rows)


def bidir_client(write_eof="ok=True", eof=True, ok=True, got=SIZE, got_a=SIZE):
    return (f"ASYNC_BIDIR size={SIZE} ok={'True' if ok else 'False'} got={got} "
            f"sent_a_bytes={got_a} eof={'True' if eof else 'False'} ok\n"
            f"BIDIR_WRITE_EOF {write_eof}\n"
            f"BIDIR_EOF received={'True' if eof else 'False'} "
            f"error={'None' if eof else 'timeout'} elapsed=1.00\n")


check("bidir_normal", "bidir", bidir_client(), target_jsonl(), "PASS", metrics=hb())
check("bidir_direct_normal", "bidir-direct", bidir_client(), target_jsonl(),
      "PASS", metrics=hb())
check("bidir_keepopen_normal", "bidir-keepopen",
      bidir_client(write_eof="ok=None"), target_jsonl(), "PASS", metrics=hb())
check("bidir_direct_keepopen_normal", "bidir-direct-keepopen",
      bidir_client(write_eof="ok=None"), target_jsonl(), "PASS", metrics=hb())
check("bidir_fatal", "bidir", bidir_client(), target_jsonl(fatal=True), "FAIL",
      metrics=hb())
check("bidir_sha_mismatch", "bidir", bidir_client(),
      target_jsonl(recv_sha="c" * 64), "FAIL", metrics=hb())
check("bidir_data_incomplete", "bidir", bidir_client(ok=False, got=SIZE // 2),
      target_jsonl(), "FAIL", metrics=hb())
check("bidir_eof_fail", "bidir", bidir_client(eof=False), target_jsonl(), "FAIL",
      metrics=hb())

print()
if FAILS:
    print(f"SELFTEST_FAIL count={len(FAILS)} cases={FAILS}")
    sys.exit(1)
print("SELFTEST_PASS all classification dispatch/regression cases passed")
sys.exit(0)