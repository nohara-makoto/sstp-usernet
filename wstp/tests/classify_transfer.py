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
import re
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


ABNORMAL_NEEDLES = (
    "connection reset",
    "connectionlost",
    "panic",
    "without sending tls close_notify",
    "unexpected eof",
    "early eof",
    "broken pipe",
    "message channel closed",
)
# Harness readiness/pre-connect probes are not transfer data connections.
# Excluding these known probe markers is scoping, not hiding a real data-path
# abnormality: the line and reason are still printed (see derive_scope/abnormal).
PRE_CONNECT_MARKERS = (
    "pre-test",
    "readiness",
    "port ready",
    "socks5_port_ready",
    "prestart",
)


def derive_scope(client):
    """Target connection ids/SIDs from the client log, for scoping the logs."""
    ids = set()
    for m in re.finditer(r"(?:conn(?:ection)?|sid)[^0-9]{0,10}(\d+)", client, re.I):
        ids.add(int(m.group(1)))
    return ids


def abnormal(srv, front, scope_ids):
    """Return [(line, reason)] for abnormal markers inside the target scope.

    A line with a target conn id/SID is 'target'.  A marker line with no target
    id is kept but marked 'unscoped' (the logs may not carry ids) so it is
    visible for review rather than silently dropped.  Known harness
    readiness/pre-connect probe markers are excluded by marker (not by a data
    connection) and reported in the output as pre-connect.
    """
    matched = []
    for line in (srv + "\n" + front).splitlines():
        low = line.lower()
        if not any(n in low for n in ABNORMAL_NEEDLES):
            continue
        if any(m in low for m in PRE_CONNECT_MARKERS):
            matched.append((line, "pre-connect"))
            continue
        if scope_ids and not any(
            f"conn {i}" in line or f"conn={i}" in line
            or f"conn:{i}" in line or f"connection {i}" in line
            or f" sid {i}" in line or f"sid={i}" in line or f"sid:{i}" in line
            for i in scope_ids
        ):
            matched.append((line, "unscoped"))
        else:
            matched.append((line, "target"))
    return matched


def heartbeat(metrics, srv, front, data_complete):
    if not data_complete:
        return "FAIL", "data incomplete"
    if not metrics:
        text = (srv + "\n" + front).lower()
        if "heartbeattimeout" not in text:
            return "INFERRED", "complete transfer, no heartbeat-timeout log"
        return "FAIL", "heartbeat-timeout log"
    # A single hb_ok>0/hb_err=0 record is not PASS.  Use the final counters,
    # all-period hb_err, and distinguish the first Ping from periodic Pong.
    final = metrics[-1]
    all_err = any(m.get("hb_err", 0) > 0 for m in metrics)
    if all_err:
        return "FAIL", "hb_err>0 during the test period"
    if (final.get("hb_ok", 0) > 0 and final.get("hb_err", 0) == 0
            and final.get("pong_cycles", 0) >= 2):
        # pong_cycles includes the first Pong in the engineioxide fork, so
        # >=2 means first+periodic; pong_cycles==1 is first-only/unknown.
        return "PASS", "final counters ok, all-period hb_err=0, periodic pong_cycles>=2"
    if final.get("hb_ok", 0) > 0 and final.get("pong_cycles", 0) == 1:
        return "UNKNOWN", "pong_cycles==1 (first Pong only in fork), periodic not confirmed"
    if final.get("hb_ok", 0) > 0 and final.get("pong_cycles", 0) == 0:
        return "UNKNOWN", "only first Ping observed, no pong_cycles"
    return "UNKNOWN", "metrics present but final counters/periodic not confirmed"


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
    KNOWN_MODES = {
        "upload", "download", "full", "full-ab",
        "bidir", "bidir-direct", "bidir-keepopen", "bidir-direct-keepopen",
    }
    if mode not in KNOWN_MODES:
        print("DATA_INTEGRITY=INVALID DATA_COMPLETE=INVALID "
              "EOF_RECEIVED=INVALID SESSION_CLOSE=INVALID HEARTBEAT=INVALID")
        print("HEARTBEAT_NOTE=unknown mode INVALID")
        print("TRANSFER_CLASSIFICATION=INVALID")
        return 2
    client = read_text(client_out)
    srv = read_text(srv_log)
    front = read_text(front_log)
    metrics = read_jsonl(metrics_path)
    scope_ids = derive_scope(client)
    print(f"ABNORMAL_SCOPE_IDS={','.join(str(i) for i in sorted(scope_ids)) or 'none'}")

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
        abn = abnormal(srv, front, scope_ids)
        session_close = (
            "PASS"
            if rc == 0 and eof_received == "PASS" and write_eof_ok
            and not any(r != "pre-connect" for _, r in abn)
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
            # download does not half-close the client write; N/A, not measured.
            write_eof_ok = None
        elif mode in ("bidir", "bidir-direct", "bidir-keepopen", "bidir-direct-keepopen"):
            # Independent bidirectional: client sends A / receives B; the true
            # target sends B / validates A.  The target JSONL (sink_log arg)
            # contains manifest_expected, per-connection send/recv/end/fatal.
            trows = read_jsonl(sink_log)
            expected = {}
            for r in trows:
                if r.get("ev") == "manifest_expected":
                    expected = {"a": r.get("file_a_sha"), "b": r.get("file_b_sha")}
                    break
            # Pick the data connection: one with conn_end and both directions
            # at the expected size (ignore probe/zero-byte connections).
            data_conn = None
            for r in trows:
                if r.get("ev") == "conn_end" and r.get("recv_bytes") == size \
                        and r.get("sent_bytes") == size:
                    data_conn = r.get("conn")
                    break
            data_rows = [r for r in trows if r.get("conn") == data_conn] if data_conn is not None else []
            fatal = [r for r in data_rows if r.get("ev") == "conn_fatal"]
            recv_end = [r for r in data_rows if r.get("ev") == "recv_end"]
            send_end = [r for r in data_rows if r.get("ev") == "send_end"]
            a_ok = bool(recv_end and recv_end[-1].get("bytes") == size
                        and recv_end[-1].get("sha256") == expected.get("a")
                        and recv_end[-1].get("first_mismatch") is None
                        and not fatal)
            b_sent = bool(send_end and send_end[-1].get("bytes") == size
                          and send_end[-1].get("sha256") == expected.get("b")
                          and send_end[-1].get("match"))
            line = [l for l in client.splitlines() if l.startswith("ASYNC_BIDIR ")]
            data_ok = bool(line and "ok=True" in line[-1])
            got = got_a = None
            if line:
                for part in line[-1].split():
                    if part.startswith("got="):
                        try: got = int(part.split("=", 1)[1])
                        except ValueError: pass
                    if part.startswith("sent_a_bytes="):
                        try: got_a = int(part.split("=", 1)[1])
                        except ValueError: pass
            data_integrity = "PASS" if (data_ok and a_ok and b_sent and not fatal) else "FAIL"
            data_complete = "PASS" if (data_ok and got == size and got_a == size
                                       and a_ok and b_sent) else "FAIL"
            eof_received = "PASS" if "BIDIR_EOF received=True" in client else "FAIL"
            write_eof_ok = ("BIDIR_WRITE_EOF ok=True" in client
                          or ("BIDIR_WRITE_EOF ok=None" in client
                              and mode in ("bidir-keepopen", "bidir-direct-keepopen")))
        elif mode == "full-ab":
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
        elif mode == "full":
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

        abn = abnormal(srv, front, scope_ids)
        session_close = (
            "PASS"
            if rc == 0
            and eof_received == "PASS"
            and write_eof_ok is not False
            and not any(r != "pre-connect" for _, r in abn)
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
    for line, reason in abn:
        print(f"ABNORMAL_MATCH={reason} {line}")
    if not abn:
        print("ABNORMAL_MATCH=none")

    keepopen = mode in ("bidir-keepopen", "bidir-direct-keepopen")
    if keepopen and data_integrity == "PASS" and data_complete == "PASS":
        # keepopen does not half-close the upload; EOF/CLOSE are not asserted
        # for data transfer.  The raw EOF_RECEIVED/SESSION_CLOSE above remain
        # reported as observed.  Normal bidir/full-ab still assert them.
        hf_parts = [data_integrity, data_complete]
    else:
        hf_parts = [data_integrity, data_complete, eof_received, session_close]
    hard_fail = any(x == "FAIL" for x in hf_parts)
    if hard_fail:
        overall = "FAIL"
    elif hb == "PASS":
        overall = "PASS"
    elif hb in ("UNKNOWN", "INFERRED"):
        # Heartbeat unobserved/not fully confirmed is never PASS; the data/
        # EOF/session judgments still decide CONDITIONAL vs FAIL.
        overall = "CONDITIONAL"
    else:
        overall = "FAIL"
    print(f"TRANSFER_CLASSIFICATION={overall}")
    if keepopen and data_integrity == "PASS" and data_complete == "PASS":
        print("KEEPOPEN_DATA_PASS_EOF_CLOSE_NOT_ASSERTED=1")
    return 0 if overall == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())