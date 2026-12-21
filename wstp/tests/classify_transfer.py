#!/usr/bin/env python3
"""Independent transfer classifier for upload/download/full-duplex runs.

Usage:
  classify_transfer.py <mode> <client.out> <sink.log|-> <srv.log> <front.log>
                       <metrics.jsonl|-> <expected_size> <client_rc>

mode: upload | download | full

The five judgments are deliberately independent:
  DATA_INTEGRITY  the bytes received so far match the position-dependent pattern
  DATA_COMPLETE   the expected total size was received with matching content
  EOF_RECEIVED    the peer/EOF was observed at the client (and at the sink for upload)
  SESSION_CLOSE   clean client exit, EOF, no abnormal reset/EOF log
  HEARTBEAT       direct engineioxide metrics when available, otherwise inferred
                  from a complete transfer with no heartbeat-timeout log

NOT_MEASURED / INFERRED are never reported as PASS.  The overall verdict is
PASS only when rc==0 and all five are PASS; otherwise FAIL (or CONDITIONAL when
the only non-PASS is an inferred heartbeat and every data/EOF/session judgment
passed).
"""
import json
import os
import sys


def read_text(path):
    try:
        with open(path, errors="replace") as f:
            return f.read()
    except OSError:
        return ""


def read_jsonl(path):
    if not path or path == "-":
        return []
    try:
        with open(path, errors="replace") as f:
            return [json.loads(line) for line in f if line.startswith("{")]
    except (OSError, ValueError):
        return []


def abnormal(srv, front):
    text = (srv + "\n" + front).lower()
    needles = (
        "connection reset",
        "connectionlost",
        "panic",
        "without sending tls close_notify",
        "unexpected eof",
        "early eof",
        "broken pipe",
        "message channel closed",
    )
    return any(n in text for n in needles)


def heartbeat(metrics, srv, front, data_complete):
    if data_complete:
        direct = [
            m
            for m in metrics
            if m.get("hb_ok", 0) > 0
            and m.get("hb_err", 0) == 0
            and m.get("pong_cycles", 0) > 0
        ]
        if direct:
            return "PASS", "engineioxide metrics hb_ok/hb_err/pong_cycles"
        text = (srv + "\n" + front).lower()
        if "heartbeattimeout" not in text:
            return "INFERRED", "complete transfer, no heartbeat-timeout log"
        return "FAIL", "heartbeat-timeout log"
    return "FAIL", "data incomplete"


def main():
    if len(sys.argv) != 9:
        print(
            "usage: classify_transfer.py MODE CLIENT_OUT SINK_LOG SRV_LOG FRONT_LOG "
            "METRICS SIZE RC"
        )
        return 2
    mode, client_out, sink_log, srv_log, front_log, metrics_path, size_s, rc_s = sys.argv[1:9]
    mode = mode.lower()
    size = int(size_s)
    rc = int(rc_s)
    client = read_text(client_out)
    srv = read_text(srv_log)
    front = read_text(front_log)
    metrics = read_jsonl(metrics_path)

    if mode == "upload":
        sink = read_jsonl(sink_log)
        total = [x for x in sink if x.get("ev") == "total"]
        eof = [x for x in sink if x.get("ev") == "eof"]
        progress = [x for x in sink if x.get("ev") == "progress"]
        mismatch = any(x.get("first_mismatch") is not None for x in sink)
        data_integrity = "PASS" if (not mismatch and (progress or total or eof)) else "FAIL"
        data_complete = (
            "PASS"
            if total
            and total[-1].get("got") == size
            and total[-1].get("match")
            else "FAIL"
        )
        # The sink's total event is authoritative; there is no client-side
        # got=size line for upload, so a missing sink log is NOT_MEASURED.
        if not sink:
            data_integrity = "NOT_MEASURED"
            data_complete = "NOT_MEASURED"
        eof_received = "PASS" if (eof and "UPLOAD_EOF received=True" in client) else "FAIL"
        write_eof_ok = "UPLOAD_WRITE_EOF ok=True" in client
        session_close = (
            "PASS"
            if rc == 0 and eof_received == "PASS" and write_eof_ok and not abnormal(srv, front)
            else "FAIL"
        )
        hb, hb_note = heartbeat(metrics, srv, front, data_complete == "PASS")
        # A missing sink log is a harness problem, not a transfer result.
        if not sink:
            data_integrity = "NOT_MEASURED"
            data_complete = "NOT_MEASURED"
            hb = "NOT_MEASURED"
            hb_note = "sink log unavailable"
            data_complete = "NOT_MEASURED"
    else:
        if mode == "download":
            line = [l for l in client.splitlines() if l.startswith("ASYNC_DOWNLOAD ")]
            data_ok = bool(line and "ok=True" in line[-1])
            got = None
            if line:
                for part in line[-1].split():
                    if part.startswith("got="):
                        try:
                            got = int(part.split("=", 1)[1])
                        except ValueError:
                            pass
            data_integrity = "PASS" if data_ok else "FAIL"
            data_complete = "PASS" if data_ok and got == size else "FAIL"
            eof_received = "PASS" if "DOWNLOAD_EOF received=True" in client else "FAIL"
            write_eof_ok = True
        if mode == "full-ab":
            line = [l for l in client.splitlines() if l.startswith("ASYNC_FULL_AB ")]
            data_ok = bool(line and "ok=True" in line[-1])
            got = None
            got_a = None
            if line:
                for part in line[-1].split():
                    if part.startswith("got="):
                        try:
                            got = int(part.split("=", 1)[1])
                        except ValueError:
                            pass
                    if part.startswith("got_a="):
                        try:
                            got_a = int(part.split("=", 1)[1])
                        except ValueError:
                            pass
            data_integrity = "PASS" if data_ok else "FAIL"
            data_complete = (
                "PASS"
                if data_ok and got == size and got_a == size
                else "FAIL"
            )
            eof_received = "PASS" if "FULL_AB_EOF received=True" in client else "FAIL"
            write_eof_ok = "FULL_AB_WRITE_EOF ok=True" in client
        else:  # full
            line = [l for l in client.splitlines() if l.startswith("ASYNC_FULL ")]
            data_ok = bool(line and "ok=True" in line[-1])
            got = None
            if line:
                for part in line[-1].split():
                    if part.startswith("got="):
                        try:
                            got = int(part.split("=", 1)[1])
                        except ValueError:
                            pass
            data_integrity = "PASS" if data_ok else "FAIL"
            data_complete = "PASS" if data_ok and got == size else "FAIL"
            eof_received = "PASS" if "FULL_EOF received=True" in client else "FAIL"
            write_eof_ok = "FULL_WRITE_EOF ok=True" in client

        session_close = (
            "PASS"
            if rc == 0
            and eof_received == "PASS"
            and write_eof_ok
            and not abnormal(srv, front)
            else "FAIL"
        )
        hb, hb_note = heartbeat(metrics, srv, front, data_complete == "PASS")

    if mode == "upload":
        print(
            f"DATA_INTEGRITY={data_integrity} DATA_COMPLETE={data_complete} "
            f"EOF_RECEIVED={eof_received} SESSION_CLOSE={session_close} HEARTBEAT={hb}"
        )
        print(f"HEARTBEAT_NOTE={hb_note} CLIENT_WRITE_EOF={'PASS' if write_eof_ok else 'FAIL'} RC={rc}")
    else:
        print(
            f"DATA_INTEGRITY={data_integrity} DATA_COMPLETE={data_complete} "
            f"EOF_RECEIVED={eof_received} SESSION_CLOSE={session_close} HEARTBEAT={hb}"
        )
        print(f"HEARTBEAT_NOTE={hb_note} RC={rc}")

    hard_fail = any(
        x == "FAIL"
        for x in (data_integrity, data_complete, eof_received, session_close)
    )
    if hard_fail:
        overall = "FAIL"
    elif hb == "PASS":
        overall = "PASS"
    elif hb == "INFERRED":
        overall = "CONDITIONAL"
    else:
        overall = "FAIL"
    print(f"TRANSFER_CLASSIFICATION={overall}")
    return 0 if overall == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())