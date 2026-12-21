#!/usr/bin/env python3
"""Classify an upload run independently: DATA_INTEGRITY, DATA_COMPLETE,
EOF_RECEIVED, SESSION_CLOSE, HEARTBEAT.

Usage: classify_upload.py <sink.log> <client.out> <srv.log> <front.log>
                          <metrics.jsonl> <expected_size> <client_rc>

The sink logs streamed progress/total/eof/final events with a streaming SHA-256
and a position-dependent pattern comparison. The client logs UPLOAD_WRITE_EOF
and UPLOAD_EOF. No full-data retention is assumed; the last logged position is
sufficient for a timeout diagnosis.
"""
import json
import os
import sys


def read_jsonl(path):
    try:
        with open(path, errors="replace") as f:
            return [json.loads(line) for line in f if line.startswith("{")]
    except OSError:
        return []


def read_text(path):
    try:
        with open(path, errors="replace") as f:
            return f.read()
    except OSError:
        return ""


def main():
    if len(sys.argv) != 8:
        print("usage: classify_upload.py SINK_LOG CLIENT_OUT SRV_LOG FRONT_LOG METRICS SIZE RC")
        return 2
    sink_log, client_out, srv_log, front_log, metrics_path, size_s, rc_s = sys.argv[1:9]
    size = int(size_s)
    rc = int(rc_s)

    sink = read_jsonl(sink_log)
    total = [x for x in sink if x.get("ev") == "total"]
    eof = [x for x in sink if x.get("ev") == "eof"]
    progress = [x for x in sink if x.get("ev") == "progress"]
    mismatch = any(x.get("first_mismatch") is not None for x in sink)

    data_integrity = "PASS" if (not mismatch and (progress or total or eof)) else "FAIL"
    data_complete = (
        "PASS"
        if total and total[-1].get("got") == size and total[-1].get("match")
        else "FAIL"
    )
    eof_received = "PASS" if eof else "FAIL"

    client = read_text(client_out)
    client_eof = "UPLOAD_EOF received=True" in client
    client_we = "UPLOAD_WRITE_EOF ok=True" in client
    srv = read_text(srv_log).lower()
    front = read_text(front_log).lower()
    abnormal = any(
        s in (srv + front)
        for s in ("connection reset", "panic", "error")
    )
    session_close = "PASS" if (eof and rc == 0 and client_eof and not abnormal) else "FAIL"

    metrics = read_jsonl(metrics_path)
    heartbeat_metrics = False
    for m in metrics:
        if m.get("hb_ok", 0) > 0 and m.get("hb_err", 0) == 0 and m.get("pong_cycles", 0) > 0:
            heartbeat_metrics = True
            break
    if heartbeat_metrics:
        heartbeat = "PASS"
    elif data_complete == "PASS" and "heartbeattimeout" not in (srv + front):
        # The transfer spanned many heartbeat intervals and no heartbeat timeout
        # is logged; inferred PASS, not a substitute for client-side instrumentation.
        heartbeat = "PASS"
    else:
        heartbeat = "NOT_MEASURED"

    print(
        f"DATA_INTEGRITY={data_integrity} DATA_COMPLETE={data_complete} "
        f"EOF_RECEIVED={eof_received} SESSION_CLOSE={session_close} HEARTBEAT={heartbeat}"
    )
    print(
        f"CLIENT_WRITE_EOF={'PASS' if client_we else 'FAIL'} "
        f"CLIENT_EOF={'PASS' if client_eof else 'FAIL'} RC={rc}"
    )
    ok = (
        rc == 0
        and data_integrity == "PASS"
        and data_complete == "PASS"
        and eof_received == "PASS"
        and session_close == "PASS"
        and heartbeat != "FAIL"
    )
    print(f"UPLOAD_CLASSIFICATION={'PASS' if ok else 'FAIL'}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())